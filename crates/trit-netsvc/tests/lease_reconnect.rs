//! Loopback tests of session leases, disconnect handling and reconnect:
//! lease retention, same-session resume, lease expiry, `lease_ticks == 0`,
//! same-identity takeover, automatic reconnect and identity binding.

mod common;

use std::time::Duration;

use common::*;
use trit_link::{ClientId, SessionToken};
use trit_netsvc::{
    AutoReconnectConfig, ClientService, ClientServiceConfig, ClientState, NetServiceError,
};

#[test]
fn disconnect_keeps_lease_and_reconnect_resumes_same_session() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        manual_service_config(50),
    );
    let mut client = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");
    let client_id = client.client_id().unwrap();
    let session = client.session().unwrap();
    let body = client.welcome().unwrap().body;
    assert_eq!(client_id, ClientId::new(1));
    assert_eq!(session, SessionToken::new(1));

    // Tick 1: move, reconcile, replicate.
    let input = client.send_input([600, 0, 0]).expect("input 1");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut client, |_, c| {
        c.tick() == Some(1) && c.last_command_ack().is_some()
    }));
    assert_eq!(client.predicted_center_mm(), Some([10, 0, 0]));

    // Drop the transport without Leave: the session is retained as a lease.
    client.drop_transport();
    assert_eq!(client.state(), ClientState::Disconnected);
    let info = client.disconnect_info().expect("disconnect info");
    assert!(info.can_reconnect);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().disconnected == 1
    }));
    assert_eq!(server.lease_count(), 1);
    let lease = server.lease(client_id).expect("lease retained").clone();
    assert_eq!(lease.identity, "alice");
    assert_eq!(lease.client, client_id);
    assert_eq!(lease.session, session);
    assert_eq!(lease.body, body);
    assert_eq!(lease.name, "alice");
    assert_eq!(lease.disconnected_at_tick, 1);
    assert_eq!(lease.expires_at_tick, 51);
    assert_eq!(lease.remaining_ticks(1), 50);
    assert!(!lease.is_expired(50));
    assert!(lease.is_expired(51));
    assert!(server.online_clients().is_empty());
    // The authority still owns the session and body while leased.
    assert_eq!(server.server().client_count(), 1);
    assert_eq!(server.server().body_of(client_id), Some(body));
    let clients = server.clients();
    assert_eq!(clients.len(), 1);
    assert!(!clients[0].connected);
    assert_eq!(clients[0].lease.as_ref(), Some(&lease));
    assert_eq!(server.leases(), vec![lease]);

    // Reconnect with the same authenticated identity inside the window.
    let report = run_while_driving_server(&mut server, || client.reconnect())
        .expect("reconnect resumes the session");
    assert!(report.resumed, "expected the lease to be resumed");
    assert_eq!(report.welcome.client, client_id);
    assert_eq!(report.welcome.session, session);
    assert_eq!(report.welcome.body, body);
    assert_eq!(report.welcome.tick, 0, "the original Welcome is resent");
    assert_eq!(report.snapshot_tick, Some(1));
    let reconcile = report
        .reconcile
        .expect("first post-reconnect snapshot reconciled");
    assert_eq!(reconcile.tick, 1);
    assert_eq!(reconcile.replayed, 0);
    assert_eq!(client.state(), ClientState::Joined);
    assert_eq!(client.client_id(), Some(client_id));
    assert_eq!(client.session(), Some(session));
    assert_eq!(client.reconnect_count(), 1);
    assert!(client.disconnect_info().is_none());
    // Predictor and replica carried over: no pending inputs, next seq is 2.
    assert!(client.predictor().unwrap().pending().is_empty());
    assert_eq!(client.predictor().unwrap().next_seq(), 2);
    assert_eq!(client.predictor().unwrap().welcome().session, session);
    assert_eq!(client.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(client.replica().latest().unwrap().tick, 1);
    // Server view: lease cleared, session online again, join count unchanged.
    assert_eq!(server.lease_count(), 0);
    assert!(server.clients()[0].connected);
    assert_eq!(server.online_clients(), vec![client_id]);
    assert_eq!(server.connection_count(), 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().reconnects == 1 && server.stats().acks >= 2
    }));
    let stats = server.stats();
    assert_eq!(stats.joins, 1);
    assert_eq!(stats.reconnects, 1);
    assert_eq!(stats.leases_created, 1);
    assert_eq!(stats.leases_expired, 0);

    // The next input continues the same session sequence and body.
    let input = client.send_input([600, 0, 0]).expect("input 2");
    assert_eq!(input.seq, 2);
    assert_eq!(input.client, client_id);
    assert_eq!(input.session, session);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 2
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut client, |_, c| c.tick() == Some(2)));
    assert_eq!(client.predicted_center_mm(), Some([20, 0, 0]));
    assert_eq!(client.visual_center_mm(), Some([20, 0, 0]));
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    let own = client.replica().player(client_id).expect("own player");
    assert_eq!(own.body, body);
    assert_eq!(own.center_mm, [20, 0, 0]);
    assert_eq!(own.last_seq, 2);
    assert_eq!(server.server().last_processed_seq(client_id), Some(2));
    assert_eq!(server.server().client_count(), 1);
}

#[test]
fn lease_expires_after_lease_ticks_and_reconnect_starts_a_fresh_session() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        manual_service_config(2),
    );
    let mut client = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");
    let old_id = client.client_id().unwrap();
    let old_session = client.session().unwrap();
    let old_body = client.welcome().unwrap().body;

    // Tick 1, then drop the transport: lease lives from tick 1 to tick 3.
    assert_eq!(server.step_once().unwrap().ticks, 1);
    client.drop_transport();
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().leases_created == 1
    }));
    let lease = server.lease(old_id).expect("lease").clone();
    assert_eq!(lease.disconnected_at_tick, 1);
    assert_eq!(lease.expires_at_tick, 3);

    // Tick 2: the lease is still alive (2 < 3).
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert_eq!(server.current_tick(), 2);
    assert_eq!(server.lease_count(), 1);
    assert_eq!(server.stats().leases_expired, 0);
    assert_eq!(server.server().client_count(), 1);
    assert_eq!(server.server().body_of(old_id), Some(old_body));

    // Tick 3: the lease expires (3 >= 3): the server leaves the session,
    // despawns the body and forgets the identity binding.
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.leases_expired, 1);
    assert_eq!(report.snapshots_sent, 0);
    assert_eq!(server.current_tick(), 3);
    assert_eq!(server.lease_count(), 0);
    assert_eq!(server.stats().leases_expired, 1);
    assert_eq!(server.server().client_count(), 0);
    assert_eq!(server.server().body_of(old_id), None);
    assert!(server.clients().is_empty());
    assert!(server.leases().is_empty());

    // Reconnecting now starts a brand-new session with a new client id,
    // session token, body and predictor sequence.
    let report = run_while_driving_server(&mut server, || client.reconnect())
        .expect("reconnect after expiry");
    assert!(!report.resumed, "expired lease must not resume");
    assert_ne!(report.welcome.client, old_id);
    assert_ne!(report.welcome.session, old_session);
    assert_ne!(report.welcome.body, old_body);
    assert_eq!(report.welcome.client, ClientId::new(2));
    assert_eq!(report.welcome.session, SessionToken::new(2));
    assert_eq!(report.welcome.tick, 3);
    assert_eq!(report.snapshot_tick, Some(3));
    assert_eq!(client.state(), ClientState::Joined);
    assert_eq!(client.client_id(), Some(ClientId::new(2)));
    assert_eq!(client.session(), Some(SessionToken::new(2)));
    assert_eq!(client.tick(), Some(3));
    assert_eq!(client.predictor().unwrap().next_seq(), 1);
    assert_eq!(client.replica().players().len(), 1);
    assert_eq!(client.replica().players()[0].client, ClientId::new(2));
    // Second client spawns 1000 mm along +x (spawn spacing).
    assert_eq!(client.predicted_center_mm(), Some([1_000, 0, 0]));
    assert_eq!(
        client.replica().player(ClientId::new(2)).unwrap().center_mm,
        [1_000, 0, 0]
    );
    let stats = server.stats();
    assert_eq!(stats.joins, 2);
    assert_eq!(stats.reconnects, 0);
    assert_eq!(stats.leases_created, 1);
    assert_eq!(stats.leases_expired, 1);

    // The fresh session plays normally with sequence 1 on the new session.
    let input = client.send_input([600, 0, 0]).expect("fresh input");
    assert_eq!(input.seq, 1);
    assert_eq!(input.client, ClientId::new(2));
    assert_eq!(input.session, SessionToken::new(2));
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut client, |_, c| c.tick() == Some(4)));
    assert_eq!(client.predicted_center_mm(), Some([1_010, 0, 0]));
    assert_eq!(
        client.replica().player(ClientId::new(2)).unwrap().center_mm,
        [1_010, 0, 0]
    );
}

#[test]
fn lease_ticks_zero_leaves_immediately_on_disconnect() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        manual_service_config(0),
    );
    let mut client = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");
    let old_id = client.client_id().unwrap();
    let old_session = client.session().unwrap();

    client.drop_transport();
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().disconnected == 1
    }));
    let stats = server.stats();
    assert_eq!(stats.leases_created, 0);
    assert_eq!(stats.leases_expired, 0);
    assert_eq!(stats.leaves, 1);
    assert_eq!(server.lease_count(), 0);
    assert_eq!(server.server().client_count(), 0);
    assert_eq!(server.server().body_of(old_id), None);
    assert!(server.clients().is_empty());
    assert!(server.online_clients().is_empty());

    // No identity binding remains: reconnect is a fresh join.
    let report = run_while_driving_server(&mut server, || client.reconnect())
        .expect("reconnect after immediate leave");
    assert!(!report.resumed);
    assert_ne!(report.welcome.client, old_id);
    assert_ne!(report.welcome.session, old_session);
    assert_eq!(report.welcome.client, ClientId::new(2));
    assert_eq!(server.stats().joins, 2);
    assert_eq!(server.stats().reconnects, 0);
    assert_eq!(server.lease_count(), 0);
}

#[test]
fn reconnect_takeover_replaces_the_online_connection_of_the_same_identity() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        manual_service_config(50),
    );
    let mut first = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("first connection joins");
    let client_id = first.client_id().unwrap();
    let session = first.session().unwrap();
    let body = first.welcome().unwrap().body;

    // A second connection authenticating as the same identity takes the
    // session over without waiting for the first transport to be noticed dead.
    let mut second = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("second connection takes over");
    assert_eq!(second.state(), ClientState::Joined);
    assert_eq!(second.client_id(), Some(client_id));
    assert_eq!(second.session(), Some(session));
    assert_eq!(second.welcome().unwrap().body, body);
    assert_eq!(second.welcome().unwrap().tick, 0);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().reconnects == 1 && server.stats().disconnected == 1
    }));
    let stats = server.stats();
    assert_eq!(stats.joins, 1);
    assert_eq!(stats.reconnects, 1);
    assert_eq!(stats.leases_created, 0);
    assert_eq!(server.connection_count(), 1);
    assert_eq!(server.online_clients(), vec![client_id]);
    assert_eq!(server.clients().len(), 1);
    assert_eq!(server.lease_count(), 0);

    // The first connection was closed by the server and reports a plain
    // disconnect that could be reconnected.
    assert!(drive_until(|| {
        let report = first.poll(Duration::from_millis(10)).unwrap();
        report.disconnected
    }));
    assert_eq!(first.state(), ClientState::Disconnected);
    let info = first.disconnect_info().expect("disconnect info");
    assert!(info.can_reconnect);
    // No snapshot was delivered to the old connection after the takeover.
    assert_eq!(first.tick(), Some(0));

    // The second connection owns the session and receives the snapshots.
    let input = second
        .send_input([600, 0, 0])
        .expect("input on new connection");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let report = second.poll(Duration::from_millis(10)).unwrap();
        report.snapshots > 0 && second.tick() == Some(1)
    }));
    assert_eq!(second.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(server.server().last_processed_seq(client_id), Some(1));
    assert_eq!(server.server().client_count(), 1);

    // The old client closing itself sends no Leave (it is not joined anymore).
    first
        .disconnect()
        .expect("local close of disconnected client");
    assert_eq!(first.state(), ClientState::Closed);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().leaves == 0 && server.connection_count() == 1
    }));
    assert_eq!(server.stats().joins, 1);
    assert_eq!(server.stats().reconnects, 1);
    assert_eq!(server.online_clients(), vec![client_id]);
}

#[test]
fn auto_reconnect_resumes_the_session_and_preserves_the_sequence() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        manual_service_config(100),
    );
    let auto = AutoReconnectConfig {
        max_attempts: 5,
        backoff: Duration::from_millis(10),
        max_total: Duration::from_secs(3),
    };
    let config = ClientServiceConfig {
        auto_reconnect: Some(auto),
        ..client_config()
    };
    let mut client_a = run_while_driving_server(&mut server, || {
        ClientService::connect(
            connector_for(&id),
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            config,
        )
    })
    .expect("client a joins");
    let client_id = client_a.client_id().unwrap();
    let session = client_a.session().unwrap();

    // Tick 1: input seq 1 applied and reconciled.
    let first = client_a.send_input([600, 0, 0]).expect("input 1");
    assert_eq!(first.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut client_a, |_, c| {
        c.tick() == Some(1) && c.last_command_ack().is_some()
    }));
    assert_eq!(client_a.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(client_a.predictor().unwrap().next_seq(), 2);

    // A second connection of the same identity takes the session over.
    let mut client_b = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("client b takes over");
    assert_eq!(client_b.client_id(), Some(client_id));
    assert_eq!(client_b.session(), Some(session));
    assert_eq!(client_b.tick(), Some(1));

    // Client A notices the loss inside poll() and auto-reconnects within the
    // same call, taking the session back.
    let report = run_while_driving_server(&mut server, || client_a.poll(Duration::from_millis(40)))
        .expect("poll with auto reconnect");
    assert!(report.disconnected, "report: {report:?}");
    assert!(report.reconnected, "auto reconnect failed: {report:?}");
    assert_eq!(report.reconnect_attempts, 1);
    // The pre-disconnect poll loop processed no snapshot; the snapshot applied
    // inside the automatic reconnect is reported through `reconcile`.
    assert_eq!(report.snapshots, 0);
    assert_eq!(report.acks_sent, 0);
    assert!(report.reconcile.is_some());
    assert_eq!(client_a.state(), ClientState::Joined);
    assert_eq!(client_a.client_id(), Some(client_id));
    assert_eq!(client_a.session(), Some(session));
    assert_eq!(client_a.reconnect_count(), 1);
    assert_eq!(client_a.tick(), Some(1));
    assert!(client_a.disconnect_info().is_none());
    // Predictor and sequence carried over; the visual state is unchanged.
    assert_eq!(client_a.predictor().unwrap().next_seq(), 2);
    assert!(client_a.predictor().unwrap().pending().is_empty());
    assert_eq!(client_a.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(client_a.correction_mm(), [0, 0, 0]);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().reconnects == 2
    }));

    // Client B was taken over: plain disconnect, no automatic reconnect.
    assert!(drive_until(|| {
        let report = client_b.poll(Duration::from_millis(10)).unwrap();
        report.disconnected
    }));
    assert_eq!(client_b.state(), ClientState::Disconnected);
    assert!(client_b.disconnect_info().unwrap().can_reconnect);
    assert_eq!(client_b.reconnect_count(), 0);

    // Client A continues with sequence 2 on the resumed session; the server
    // accepts it and moves the same body again.
    let second = client_a.send_input([600, 0, 0]).expect("input 2");
    assert_eq!(second.seq, 2);
    assert_eq!(second.session, session);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 2
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut client_a, |_, c| {
        c.tick() == Some(2) && c.last_command_ack().is_some()
    }));
    assert_eq!(client_a.last_command_ack().unwrap().processed_seq, 2);
    assert_eq!(client_a.predicted_center_mm(), Some([20, 0, 0]));
    assert_eq!(client_a.correction_mm(), [0, 0, 0]);
    assert_eq!(server.server().last_processed_seq(client_id), Some(2));
    let stats = server.stats();
    assert_eq!(stats.joins, 1);
    assert_eq!(stats.reconnects, 2);
}

#[test]
fn password_identity_is_the_lease_key_not_the_display_name() {
    let id = test_identity();
    let (mut server, addr) = start_password_server(
        &id,
        password_store(&[("alice", PASSWORD_A), ("bob", PASSWORD_B)]),
        test_server_config(),
        manual_service_config(100),
    );
    let mut alice = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", password_auth("alice", PASSWORD_A))
    })
    .expect("alice joins");
    let alice_id = alice.client_id().unwrap();
    let alice_session = alice.session().unwrap();
    assert_eq!(alice_id, ClientId::new(1));

    alice.drop_transport();
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().leases_created == 1
    }));
    let lease = server.lease(alice_id).expect("alice's lease").clone();
    assert_eq!(lease.identity, "alice");
    assert_eq!(lease.name, "alice");
    assert_eq!(lease.session, alice_session);

    // Bob authenticates as himself but joins using alice's display name: the
    // lease is keyed by the authenticated username, so bob gets a fresh
    // session and alice's lease stays untouched.
    let mut bob = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", password_auth("bob", PASSWORD_B))
    })
    .expect("bob joins with the same display name");
    assert_eq!(bob.client_id(), Some(ClientId::new(2)));
    assert_eq!(bob.session(), Some(SessionToken::new(2)));
    assert_eq!(server.lease_count(), 1);
    assert!(server.lease(alice_id).is_some());
    let stats = server.stats();
    assert_eq!(stats.joins, 2);
    assert_eq!(stats.reconnects, 0);
    assert_eq!(server.online_clients(), vec![ClientId::new(2)]);

    // Alice with the wrong password cannot resume her lease.
    let refused = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", password_auth("alice", PASSWORD_WRONG))
            .map(|client| client.state())
    });
    assert!(
        matches!(refused, Err(NetServiceError::Auth(_))),
        "unexpected: {:?}",
        refused.err()
    );
    assert_eq!(server.lease_count(), 1);
    assert_eq!(server.stats().joins, 2);
    assert_eq!(server.stats().reconnects, 0);
    assert_eq!(server.online_clients(), vec![ClientId::new(2)]);

    // Alice with the right password resumes her leased session (same client
    // id, session token and body), despite bob being online as "alice".
    let report = run_while_driving_server(&mut server, || alice.reconnect())
        .expect("alice resumes her lease");
    assert!(report.resumed);
    assert_eq!(report.welcome.client, alice_id);
    assert_eq!(report.welcome.session, alice_session);
    assert_eq!(server.lease_count(), 0);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().reconnects == 1
    }));
    assert_eq!(server.stats().joins, 2);
    assert_eq!(
        server.online_clients(),
        vec![ClientId::new(1), ClientId::new(2)]
    );
    // Both clients still play independently after the resume.
    let input = alice.send_input([600, 0, 0]).expect("alice input");
    assert_eq!(input.seq, 1);
    assert_eq!(input.client, alice_id);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut alice, |_, c| c.tick() == Some(1)));
    assert!(pump_until(&mut server, &mut bob, |_, c| c.tick() == Some(1)));
    assert_eq!(
        alice.replica().player(alice_id).unwrap().center_mm,
        [10, 0, 0]
    );
    assert_eq!(
        bob.replica().player(alice_id).unwrap().center_mm,
        [10, 0, 0]
    );
    assert_eq!(
        bob.replica().player(ClientId::new(2)).unwrap().center_mm,
        [1_000, 0, 0]
    );
}
