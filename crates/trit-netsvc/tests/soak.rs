//! Two-client soak: scheduled manual ticks, periodic inputs, lease retention,
//! disconnect/reconnect of one client while the other keeps playing, and
//! clean cumulative statistics.

mod common;
mod scene_common;

use std::time::Duration;

use common::*;
use scene_common::*;
use trit_netsvc::{ClientState, ResourceInputHandler, SceneClientService, SceneServerService};
use trit_scene::ComponentValue;

const TICKS: u64 = 80;

fn tick_both(
    server: &mut SceneServerService,
    alice: &mut SceneClientService,
    bob: &mut SceneClientService,
    expected_tick: u64,
) {
    server.step_once().expect("step_once");
    assert!(pump_scene_until(server, alice, |_s, c| c.tick() >= expected_tick));
    assert!(pump_scene_until(server, bob, |_s, c| c.tick() >= expected_tick));
    // Drain the acknowledgements the clients just sent so the next delta uses
    // the fresh baseline.
    let _ = server.poll(Duration::from_millis(1));
}

#[test]
fn two_clients_soak_with_reconnect_and_leases() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let entity = spawn_entity(&mut runtime, [0, 0, 0]);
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
    let mut bob = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "bob",
            psk_auth("bob", SECRET_B),
            scene_client_config(None),
        )
    })
    .expect("bob joins");
    let alice_id = alice.client_id().unwrap();
    let bob_id = bob.client_id().unwrap();
    assert_ne!(alice_id, bob_id);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks >= 2));
    assert!(drive_scene_server_until(&mut server, |s| {
        s.client(alice_id).is_some_and(|c| !c.force_full)
            && s.client(bob_id).is_some_and(|c| !c.force_full)
    }));

    let mut ticks = 0u64;
    let mut alice_sent = 0u64;
    let mut bob_sent = 0u64;
    let mut last_alice = ComponentValue::Int(0);
    let mut last_bob = ComponentValue::Int(0);

    for round in 0..TICKS {
        if round == 32 {
            // Alice drops without Leave; her session is retained by a lease.
            alice.drop_transport();
            assert!(drive_scene_server_until(&mut server, |s| {
                s.leases()
                    .iter()
                    .any(|lease| lease.client == alice_id && lease.identity == "alice")
            }));
            assert_eq!(alice.state(), ClientState::Disconnected);

            // Bob keeps playing while Alice is offline: one tick advances and
            // reaches Bob only.
            ticks += 1;
            server.step_once().unwrap();
            assert!(pump_scene_until(&mut server, &mut bob, |_s, c| {
                c.tick() >= ticks
            }));
            assert_eq!(bob.client_id(), Some(bob_id));
            assert!(drive_scene_server_until(&mut server, |s| {
                s.leases().iter().any(|lease| lease.client == alice_id)
            }));

            // Alice resumes within the lease: same client id, session and
            // sequence space.
            let report = run_while_driving_scene_server(&mut server, || alice.reconnect())
                .expect("alice reconnects within lease");
            assert!(report.resumed);
            assert!(report.welcome.resumed);
            assert_eq!(report.welcome.client_id, alice_id);
            assert_eq!(alice.client_id(), Some(alice_id));
            assert_eq!(alice.state(), ClientState::Joined);
            assert_eq!(alice.reconnect_count(), 1);
            assert_eq!(alice.tick(), ticks);
            assert!(
                server.leases().is_empty(),
                "resumed session clears its lease"
            );
            continue;
        }

        if round % 5 == 0 {
            let payload = ComponentValue::Int(round as i64);
            alice_sent += 1;
            assert_eq!(alice.send_input(payload.clone()).unwrap(), alice_sent);
            last_alice = payload;
            let payload = ComponentValue::Int(round as i64 + 1_000);
            bob_sent += 1;
            assert_eq!(bob.send_input(payload.clone()).unwrap(), bob_sent);
            last_bob = payload;
        }
        ticks += 1;
        tick_both(&mut server, &mut alice, &mut bob, ticks);
    }

    assert_eq!(ticks, TICKS);
    assert_eq!(alice.tick(), TICKS);
    assert_eq!(bob.tick(), TICKS);
    assert_eq!(alice.state(), ClientState::Joined);
    assert_eq!(bob.state(), ClientState::Joined);
    assert!(alice.last_reject().is_none());
    assert!(bob.last_reject().is_none());
    assert!(alice
        .last_command_ack()
        .is_some_and(|ack| ack.accepted && ack.seq == alice_sent));
    assert!(bob
        .last_command_ack()
        .is_some_and(|ack| ack.accepted && ack.seq == bob_sent));

    // Authoritative state and statistics: every tick ran, every input was
    // applied to the right client's resource slot, nothing failed.
    let stats = server.stats();
    assert_eq!(stats.ticks, TICKS);
    assert_eq!(stats.tick_failures, 0);
    assert_eq!(stats.errors, 0);
    assert_eq!(stats.policy_rejects, 0);
    assert_eq!(stats.handler_failures, 0);
    assert_eq!(stats.bad_frames, 0);
    assert!(stats.reconnects >= 1);
    assert!(stats.leases_created >= 1);
    assert!(stats.joins >= 2);
    assert!(stats.snapshots_sent >= TICKS * 2);
    assert!(stats.snapshot_delta >= 10);
    assert_eq!(stats.inputs, alice_sent + bob_sent);
    assert_eq!(
        server.runtime().resources().get("net.input.1"),
        Some(&last_alice)
    );
    assert_eq!(
        server.runtime().resources().get("net.input.2"),
        Some(&last_bob)
    );
    assert!(alice.replicated().get(entity).is_some());
    assert!(bob.replicated().get(entity).is_some());
    assert!(server.online_clients().contains(&alice_id));
    assert!(server.online_clients().contains(&bob_id));

    alice.disconnect().unwrap();
    bob.disconnect().unwrap();
    let _ = server.poll(Duration::from_millis(20));
    let _ = server.shutdown();
}
