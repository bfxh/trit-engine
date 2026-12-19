//! Integration tests for AOI, bandwidth budgets, input validation, replay
//! recording, component-command prediction and the reliable UDP data plane.

mod common;
mod scene_common;

use std::net::SocketAddr;
use std::time::Duration;

use common::*;
use scene_common::*;
use trit_netcode::{DecodedSnapshot, ReplicationSnapshot};
use trit_netsvc::{
    decode_component_command, encode_component_command, ClientMessage, InputRateValidator,
    ReplicationFilter, ResourceInputHandler, SceneAoiConfig, SceneBandwidthBudget,
    SceneClientConfig, SceneClientService, SceneCommandInputHandler, SceneComponentCommand,
    SceneComponentPredictionConfig, SceneNetError, SceneRejectCode, SceneServerConfig,
    SceneSessionToken, SceneUdpClientConfig, SceneUdpServerConfig, ServerMessage, ValidatorChain,
    VelocityLimitValidator,
};
use trit_replay::SceneNetReplay;
use trit_scene::{ComponentValue, Transform};

fn pump_client_until(
    server: &mut trit_netsvc::SceneServerService,
    client: &mut SceneClientService,
    mut condition: impl FnMut(&SceneClientService) -> bool,
) -> bool {
    drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        let _ = client.poll(Duration::from_millis(8));
        condition(client)
    })
}

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

#[test]
fn aoi_filters_by_focus_hysteresis_and_clears_to_full() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let focus = spawn_entity(&mut runtime, [0, 0, 0]);
    let near = spawn_entity(&mut runtime, [500, 0, 0]);
    let edge = spawn_entity(&mut runtime, [1_500, 0, 0]);
    let far = spawn_entity(&mut runtime, [9_000, 0, 0]);
    let config = SceneServerConfig {
        aoi: Some(SceneAoiConfig {
            radius_mm: 1_000,
            hysteresis_mm: 500,
            max_entities: 10,
            focus_component: "aoi.focus".to_owned(),
        }),
        ..scene_manual_config(50)
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        config,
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
    let client_id = client.client_id().unwrap();
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks >= 1));
    // Before a focus is configured the join snapshot is unfiltered.
    assert!(client.entity_components(far).is_some());
    assert_eq!(server.client_focus(client_id), None);

    server.set_client_focus(client_id, Some(focus));
    assert_eq!(server.client_focus(client_id), Some(focus));
    server.step_once().unwrap(); // tick 1
    assert!(pump_scene_until(&mut server, &mut client, |_s, c| c.tick() >= 1));
    let replicated = client.replicated();
    assert!(replicated.get(focus).is_some(), "focus entity included");
    assert!(replicated.get(near).is_some(), "entity at 500mm included");
    assert!(
        replicated.get(edge).is_none(),
        "entity at 1500mm outside entry radius 1000 excluded"
    );
    assert!(replicated.get(far).is_none(), "far entity excluded");

    // Entry is strict at radius 1000: 1001 is still outside.
    server
        .runtime_mut()
        .scene_mut()
        .set_transform(edge, Transform::from_translation([1_001, 0, 0]))
        .unwrap();
    server.step_once().unwrap(); // tick 2
    assert!(pump_scene_until(&mut server, &mut client, |_s, c| c.tick() >= 2));
    assert!(client.entity_components(edge).is_none());

    // Entering the radius adds the entity.
    server
        .runtime_mut()
        .scene_mut()
        .set_transform(edge, Transform::from_translation([900, 0, 0]))
        .unwrap();
    server.step_once().unwrap(); // tick 3
    assert!(pump_scene_until(&mut server, &mut client, |_s, c| c.tick() >= 3));
    assert!(client.entity_components(edge).is_some());

    // Hysteresis: moving out to 1300 keeps it while previous interest holds.
    server
        .runtime_mut()
        .scene_mut()
        .set_transform(edge, Transform::from_translation([1_300, 0, 0]))
        .unwrap();
    server.step_once().unwrap(); // tick 4
    assert!(pump_scene_until(&mut server, &mut client, |_s, c| c.tick() >= 4));
    assert!(client.entity_components(edge).is_some());

    // Moving to 1600 leaves radius + hysteresis (1500) and drops it.
    server
        .runtime_mut()
        .scene_mut()
        .set_transform(edge, Transform::from_translation([1_600, 0, 0]))
        .unwrap();
    server.step_once().unwrap(); // tick 5
    assert!(pump_scene_until(&mut server, &mut client, |_s, c| c.tick() >= 5));
    assert!(client.entity_components(edge).is_none());
    assert!(client.entity_components(far).is_none());

    // Clearing the focus forces a full unfiltered snapshot again (the client
    // never saw far while focused, so a global-baseline delta would be wrong).
    server.set_client_focus(client_id, None);
    assert_eq!(server.client_focus(client_id), None);
    server.step_once().unwrap(); // tick 6
    assert!(pump_scene_until(&mut server, &mut client, |_s, c| c.tick() >= 6));
    assert!(client.entity_components(focus).is_some());
    assert!(client.entity_components(near).is_some());
    assert!(client.entity_components(edge).is_some());
    assert!(
        client.entity_components(far).is_some(),
        "clearing AOI focus must deliver the previously unfiltered entities"
    );
}

#[test]
fn bandwidth_budget_throttles_then_refills_and_delivers() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let entity = runtime.scene_mut().spawn();
    runtime
        .scene_mut()
        .set_component(entity, "blob", ComponentValue::Text("original".to_owned()))
        .unwrap();
    let config = SceneServerConfig {
        bandwidth: Some(SceneBandwidthBudget {
            bytes_per_second: 1,
            burst_bytes: Some(64),
        }),
        ..scene_manual_config(50)
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        config,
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
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks >= 1));
    assert_eq!(client.tick(), 0);
    assert!(client.entity_component(entity, "blob").is_some());
    // The join snapshot bypasses the budget and consumes no tokens.
    assert_eq!(server.stats().snapshots_throttled, 0);

    // Tick 1: a huge component change; the delta is larger than the 64-byte
    // burst and is skipped without consuming tokens or losing the baseline.
    let huge = "x".repeat(500);
    server
        .runtime_mut()
        .scene_mut()
        .set_component(entity, "blob", ComponentValue::Text(huge.clone()))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.snapshots_sent, 0);
    assert_eq!(report.snapshots_throttled, 1);
    assert!(report.bandwidth_bytes_throttled > 64);
    assert_eq!(report.bandwidth_bytes_sent, 0);
    let _ = client.poll(Duration::from_millis(20)).unwrap();
    assert_eq!(client.tick(), 0, "throttled snapshot must not arrive");

    // Tick 2: revert the component to its acknowledged tick 0 value, so the
    // delta against the still-retained tick 0 baseline fits the burst and is
    // delivered; the skipped tick lost no state.
    server
        .runtime_mut()
        .scene_mut()
        .set_component(entity, "blob", ComponentValue::Text("original".to_owned()))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert!(report.snapshots_sent >= 1);
    assert!(report.bandwidth_bytes_sent > 0);
    assert_eq!(report.snapshots_throttled, 0);
    assert!(pump_scene_until(&mut server, &mut client, |_s, c| c.tick() == 2));
    assert_eq!(
        client.entity_component(entity, "blob"),
        Some(&ComponentValue::Text("original".to_owned()))
    );
    let stats = server.stats();
    assert_eq!(stats.snapshots_throttled, 1);
    assert!(stats.bandwidth_bytes_sent > 0);
    assert!(stats.bandwidth_bytes_throttled > 64);
}

#[test]
fn input_validator_chain_rejects_policy_violations_without_handler_side_effects() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    spawn_entity(&mut runtime, [0, 0, 0]);
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(50),
        Box::new(ResourceInputHandler::new()),
    );
    let chain = ValidatorChain::new()
        .with(VelocityLimitValidator::new(1_000))
        .with(InputRateValidator::new(3, 5).unwrap());
    server.set_input_validator(Box::new(chain));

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
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks >= 1));

    // seq 1: velocity above the limit is rejected before the rate validator
    // and before the handler.
    let seq = client.send_input(kinematic_map([2_000, 0, 0])).unwrap();
    assert_eq!(seq, 1);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs >= 1));
    assert!(pump_client_until(&mut server, &mut client, |c| {
        c.last_reject().is_some_and(|r| r.seq == Some(1))
    }));
    let rejection = client.last_reject().unwrap().clone();
    assert_eq!(rejection.code, SceneRejectCode::PolicyRejected);
    assert!(rejection.message.contains("exceeds limit"), "{rejection}");
    let resource = ResourceInputHandler::resource_name(client.client_id().unwrap());
    assert!(server.runtime().resources().get(&resource).is_none());
    assert_eq!(
        server
            .client(client.client_id().unwrap())
            .unwrap()
            .last_input_seq,
        0
    );

    // seq 2, 3 and 4 are accepted (three inputs in tick 0, matching the rate
    // limit); the rejected seq 1 did not consume rate budget.
    for (seq, velocity) in [(2u64, 100i64), (3, 200), (4, 300)] {
        assert_eq!(
            client.send_input(kinematic_map([velocity, 0, 0])).unwrap(),
            seq
        );
        assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs >= seq));
        assert!(pump_client_until(&mut server, &mut client, |c| {
            c.last_command_ack()
                .is_some_and(|ack| ack.seq == seq && ack.accepted)
        }));
    }
    assert_eq!(
        server.runtime().resources().get(&resource),
        Some(&kinematic_map([300, 0, 0]))
    );
    assert_eq!(
        server
            .client(client.client_id().unwrap())
            .unwrap()
            .last_input_seq,
        4
    );

    // seq 5: fourth input in the same runtime tick hits the rate limit.
    assert_eq!(client.send_input(kinematic_map([50, 0, 0])).unwrap(), 5);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs >= 5));
    assert!(pump_client_until(&mut server, &mut client, |c| {
        c.last_reject().is_some_and(|r| r.seq == Some(5))
    }));
    let rejection = client.last_reject().unwrap().clone();
    assert_eq!(rejection.code, SceneRejectCode::PolicyRejected);
    assert!(rejection.message.contains("rate limit"), "{rejection}");
    assert_eq!(
        server.runtime().resources().get(&resource),
        Some(&kinematic_map([300, 0, 0])),
        "rejected input never reached the handler"
    );
    let stats = server.stats();
    assert_eq!(stats.inputs, 5);
    assert_eq!(stats.policy_rejects, 2);
    assert_eq!(stats.handler_failures, 0);
    assert!(stats.rejects >= 2);
    assert_eq!(stats.command_acks, 3);
}

#[test]
fn server_recording_exports_playable_net_replay() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    spawn_entity(&mut runtime, [0, 0, 0]);
    let config = SceneServerConfig {
        recording: true,
        ..scene_manual_config(50)
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        config,
        Box::new(ResourceInputHandler::new()),
    );
    assert!(server.is_recording());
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
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks >= 1));

    // Tick 1 applies two inputs queued in arrival order.
    assert_eq!(client.send_input(ComponentValue::Int(7)).unwrap(), 1);
    assert_eq!(client.send_input(ComponentValue::Int(9)).unwrap(), 2);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs == 2));
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.command_acks, 2);
    assert!(pump_scene_until(&mut server, &mut client, |_s, c| c.tick() == 1));
    assert_eq!(
        server.runtime().resources().get("net.input.1"),
        Some(&ComponentValue::Int(9))
    );
    assert_eq!(
        server
            .client(client.client_id().unwrap())
            .unwrap()
            .last_input_seq,
        2
    );

    // Tick 2 applies one more input.
    assert_eq!(client.send_input(ComponentValue::Int(11)).unwrap(), 3);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs == 3));
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.command_acks, 1);
    assert!(pump_scene_until(&mut server, &mut client, |_s, c| c.tick() == 2));

    let replay = server.take_recording().expect("recording exported");
    assert!(!server.is_recording());
    assert!(server.take_recording().is_none());
    assert_eq!(replay.len(), 2);
    assert_eq!(replay.fixed_dt_ns(), SCENE_DT_NS);
    assert_eq!(replay.frames()[0].inputs().len(), 2);
    assert_eq!(
        replay.frames()[0].inputs()[0].client,
        client.client_id().unwrap().get()
    );
    assert_eq!(
        replay.frames()[0].inputs()[0].payload,
        ComponentValue::Int(7)
    );
    assert_eq!(
        replay.frames()[0].inputs()[1].payload,
        ComponentValue::Int(9)
    );
    assert_eq!(replay.frames()[1].inputs().len(), 1);
    assert_eq!(
        replay.frames()[1].inputs()[0].payload,
        ComponentValue::Int(11)
    );

    // Binary round trip and deterministic playback into a fresh runtime.
    let bytes = replay.to_bytes().unwrap();
    let decoded = SceneNetReplay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded.frames(), replay.frames());
    let mut target = new_scene_runtime(SCENE_DT_NS);
    let play_report = decoded
        .play(&mut target, |runtime, client, payload| {
            let name = format!("net.input.{client}");
            runtime
                .resources_mut()
                .insert(&name, payload.clone())
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
        .unwrap();
    assert!(play_report.is_clean());
    assert_eq!(play_report.frames_played, 2);
    assert_eq!(
        target.resources().get("net.input.1"),
        Some(&ComponentValue::Int(11))
    );
    assert_eq!(target.tick_count(), 2);
}

#[test]
fn component_command_prediction_reconciles_and_corrects_mispredictions() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let entity = runtime.scene_mut().spawn();
    runtime
        .scene_mut()
        .set_component(entity, "value", ComponentValue::Int(1))
        .unwrap();
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(50),
        Box::new(SceneCommandInputHandler::new()),
    );
    let config = SceneClientConfig {
        command_prediction: Some(SceneComponentPredictionConfig::default()),
        ..scene_client_config(None)
    };
    let mut client = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(&id, addr, "alice", psk_auth("alice", SECRET_A), config)
    })
    .expect("alice joins with command prediction");
    assert!(client.command_prediction_config().is_some());
    assert!(client.command_predictor().is_some());
    assert_eq!(
        client
            .command_predictor()
            .unwrap()
            .state()
            .component(entity, "value"),
        Some(&ComponentValue::Int(1))
    );

    // Predict seq 1 locally, send it and reconcile with the tick 1 snapshot.
    let command = SceneComponentCommand::SetComponent {
        entity,
        name: "value".to_owned(),
        value: ComponentValue::Int(5),
    };
    assert_eq!(client.predict_command(command.clone()).unwrap(), 1);
    assert_eq!(
        client
            .command_predictor()
            .unwrap()
            .state()
            .component(entity, "value"),
        Some(&ComponentValue::Int(5))
    );
    assert_eq!(client.command_predictor().unwrap().pending_seqs(), vec![1]);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 1 && s.stats().command_acks == 1
    }));
    assert_eq!(
        server
            .runtime()
            .scene()
            .get_component(entity, "value")
            .unwrap(),
        Some(&ComponentValue::Int(5))
    );
    server.step_once().unwrap();
    assert!(pump_client_until(&mut server, &mut client, |c| c.tick() == 1));
    assert_eq!(
        client.command_predictor().unwrap().pending_seqs(),
        Vec::<u64>::new()
    );
    assert_eq!(
        client
            .command_predictor()
            .unwrap()
            .state()
            .component(entity, "value"),
        Some(&ComponentValue::Int(5))
    );
    assert!(client.last_command_ack().unwrap().accepted);
    assert_eq!(client.last_command_ack().unwrap().seq, 1);
    assert!(!client.last_command_reconcile().unwrap().mispredicted);

    // Predict seq 2; the authority diverges before the next snapshot, so the
    // reconciliation corrects the predicted state.
    let command = SceneComponentCommand::SetComponent {
        entity,
        name: "value".to_owned(),
        value: ComponentValue::Int(9),
    };
    assert_eq!(client.predict_command(command).unwrap(), 2);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 2 && s.stats().command_acks == 2
    }));
    assert_eq!(
        server
            .runtime()
            .scene()
            .get_component(entity, "value")
            .unwrap(),
        Some(&ComponentValue::Int(9))
    );
    // Simulate an authoritative change the prediction did not know about.
    server
        .runtime_mut()
        .scene_mut()
        .set_component(entity, "value", ComponentValue::Int(42))
        .unwrap();
    server.step_once().unwrap();
    assert!(pump_client_until(&mut server, &mut client, |c| c.tick() == 2));
    let reconcile = client.last_command_reconcile().unwrap();
    assert!(reconcile.mispredicted);
    assert_eq!(reconcile.acked_seq, 2);
    assert_eq!(
        client
            .command_predictor()
            .unwrap()
            .state()
            .component(entity, "value"),
        Some(&ComponentValue::Int(42))
    );

    // A command that fails locally is rejected before touching the predictor
    // and consumes no sequence number.
    let invalid = SceneComponentCommand::SetComponent {
        entity: trit_scene::EntityId(999),
        name: "value".to_owned(),
        value: ComponentValue::Int(1),
    };
    let error = client.predict_command(invalid).unwrap_err();
    assert!(matches!(error, SceneNetError::Rollback(_)), "{error:?}");
    assert!(client
        .command_predictor()
        .unwrap()
        .pending_seqs()
        .is_empty());
    assert_eq!(
        client
            .command_predictor()
            .unwrap()
            .state()
            .component(entity, "value"),
        Some(&ComponentValue::Int(42))
    );

    // Encoding helpers stay symmetric with the handler's decoder.
    let encoded = encode_component_command(&SceneComponentCommand::RemoveComponent {
        entity,
        name: "value".to_owned(),
    })
    .unwrap();
    assert!(matches!(
        decode_component_command(&encoded).unwrap(),
        SceneComponentCommand::RemoveComponent { .. }
    ));
}

#[test]
fn reliable_udp_data_plane_carries_input_snapshots_and_falls_back_and_resumes() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    spawn_entity(&mut runtime, [0, 0, 0]);
    let config = SceneServerConfig {
        udp: Some(SceneUdpServerConfig::direct(loopback())),
        ..scene_manual_config(50)
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        config,
        Box::new(ResourceInputHandler::new()),
    );
    let client_config = SceneClientConfig {
        udp: Some(SceneUdpClientConfig::direct(loopback())),
        ..scene_client_config(None)
    };
    let mut client = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            client_config,
        )
    })
    .expect("alice joins with UDP configured");
    let client_id = client.client_id().unwrap();
    assert!(client.udp_offered() || client.udp_active());
    assert!(server.udp_local_addr().is_some());

    // Offer -> accept -> reliable hello handshake completes on both sides.
    assert!(drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        let _ = client.poll(Duration::from_millis(6));
        client.udp_active() && server.udp_ready_clients().contains(&client_id)
    }));
    assert_eq!(client.udp_stats().handshakes, 1);
    assert_eq!(server.udp_stats().handshakes, 1);
    assert!(client.udp_stats().enabled && client.udp_stats().active);
    assert!(server.udp_stats().enabled);

    // Input travels over UDP; the command ack returns over UDP too.
    assert_eq!(client.send_input(ComponentValue::Int(5)).unwrap(), 1);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 1 && s.stats().command_acks == 1
    }));
    assert_eq!(
        server.runtime().resources().get("net.input.1"),
        Some(&ComponentValue::Int(5))
    );
    assert!(pump_client_until(&mut server, &mut client, |c| {
        c.last_command_ack()
            .is_some_and(|ack| ack.seq == 1 && ack.accepted)
    }));
    assert!(client.udp_stats().messages_sent >= 2, "hello + input");
    assert!(server.udp_stats().messages_received >= 1);
    assert!(client.udp_stats().packets_sent > 0 && client.udp_stats().packets_received > 0);
    assert!(server.udp_stats().packets_sent > 0 && server.udp_stats().packets_received > 0);

    // The tick snapshot is delivered through the UDP data plane.
    let messages_sent_before = server.udp_stats().messages_sent;
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert!(server.udp_stats().messages_sent > messages_sent_before);
    assert!(pump_client_until(&mut server, &mut client, |c| c.tick() == 1));
    assert_eq!(client.replicated().tick, 1);

    // Explicit suspend: UdpDisable goes over TLS, the server drops the UDP
    // peer, and inputs continue over TLS.
    let server_fallbacks = server.udp_stats().fallbacks;
    let client_fallbacks = client.udp_stats().fallbacks;
    client.suspend_udp().unwrap();
    assert!(!client.udp_active());
    assert!(drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        !server.udp_ready_clients().contains(&client_id)
            && server.udp_stats().fallbacks > server_fallbacks
    }));
    assert_eq!(client.udp_stats().fallbacks, client_fallbacks + 1);
    assert_eq!(client.send_input(ComponentValue::Int(7)).unwrap(), 2);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 2 && s.stats().command_acks == 2
    }));
    assert!(pump_client_until(&mut server, &mut client, |c| {
        c.last_command_ack()
            .is_some_and(|ack| ack.seq == 2 && ack.accepted)
    }));
    assert_eq!(
        server.runtime().resources().get("net.input.1"),
        Some(&ComponentValue::Int(7))
    );
    assert!(!client.udp_active());

    // Resume starts a fresh offer/handshake on the same transport.
    client.resume_udp().unwrap();
    assert!(drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        let _ = client.poll(Duration::from_millis(6));
        client.udp_active() && server.udp_ready_clients().contains(&client_id)
    }));
    assert_eq!(client.udp_stats().handshakes, 2);
    assert_eq!(server.udp_stats().handshakes, 2);
    assert_eq!(client.send_input(ComponentValue::Int(9)).unwrap(), 3);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 3 && s.stats().command_acks == 3
    }));
    assert!(pump_client_until(&mut server, &mut client, |c| {
        c.last_command_ack()
            .is_some_and(|ack| ack.seq == 3 && ack.accepted)
    }));
    assert_eq!(
        server.runtime().resources().get("net.input.1"),
        Some(&ComponentValue::Int(9))
    );
    assert!(client.udp_active());
}

#[test]
fn reconnecting_raw_peer_resumes_from_a_delta_baseline() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let entity = spawn_entity(&mut runtime, [0, 0, 0]);
    runtime
        .scene_mut()
        .set_component(entity, "value", ComponentValue::Int(0))
        .unwrap();
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(50),
        Box::new(ResourceInputHandler::new()),
    );
    let mut peer = RawScenePeer::connect(&id, addr, psk_auth("alice", SECRET_A));
    let (welcome, tick0) = run_while_driving_scene_server(&mut server, || peer.join("alice"));
    let session = welcome.session;
    let client_id = welcome.client_id;
    assert_eq!(tick0.tick, 0);
    peer.send(&ClientMessage::Ack { tick: 0 }, session);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks >= 1));

    // Tick 1: mutation + delta snapshot applied by the raw peer.
    server
        .runtime_mut()
        .scene_mut()
        .set_component(entity, "value", ComponentValue::Int(1))
        .unwrap();
    server.step_once().unwrap();
    let message = run_while_driving_scene_server(&mut server, || peer.recv());
    let ServerMessage::Snapshot(snapshot) = message else {
        panic!("expected snapshot tick 1, got {message:?}");
    };
    assert_eq!(snapshot.tick, 1);
    let tick1 = match decode_snapshot(&snapshot) {
        DecodedSnapshot::Delta(delta) => {
            assert_eq!(delta.base_tick, 0);
            delta.apply(&tick0).expect("tick 1 delta applies")
        }
        other => panic!("expected delta for tick 1, got {other:?}"),
    };
    peer.send(&ClientMessage::Ack { tick: 1 }, session);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.client(client_id).is_some_and(|c| c.acked_tick == Some(1))
    }));

    // Drop the TCP transport; the lease keeps the session and its history.
    drop(peer);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.leases().iter().any(|lease| lease.client == client_id)
    }));

    // While offline, tick 2 changes the entity again.
    server
        .runtime_mut()
        .scene_mut()
        .set_component(entity, "value", ComponentValue::Int(2))
        .unwrap();
    server.step_once().unwrap();
    let expected: ReplicationSnapshot = ReplicationFilter::all()
        .build_snapshot(server.runtime().scene(), server.current_tick())
        .unwrap();
    assert_eq!(expected.tick, 2);

    // Reconnect with JoinResume carrying the tick 1 baseline: the server
    // answers with an immediate delta against the retained baseline instead of
    // a full snapshot.
    let mut resumed = RawScenePeer::connect(&id, addr, psk_auth("alice", SECRET_A));
    resumed.send(
        &ClientMessage::JoinResume {
            name: "alice".to_owned(),
            resume_tick: 1,
        },
        SceneSessionToken::NONE,
    );
    let message = run_while_driving_scene_server(&mut server, || resumed.recv());
    let ServerMessage::Welcome(resumed_welcome) = message else {
        panic!("expected welcome, got {message:?}");
    };
    assert!(resumed_welcome.resumed);
    assert_eq!(resumed_welcome.client_id, client_id);
    assert_eq!(resumed_welcome.session, session);
    let message = run_while_driving_scene_server(&mut server, || resumed.recv());
    let ServerMessage::Snapshot(resumed_snapshot) = message else {
        panic!("expected resume snapshot, got {message:?}");
    };
    assert_eq!(resumed_snapshot.tick, 2);
    match decode_snapshot(&resumed_snapshot) {
        DecodedSnapshot::Delta(delta) => {
            assert_eq!(delta.base_tick, 1);
            assert_eq!(delta.tick, 2);
            let applied = delta.apply(&tick1).expect("resume delta applies to tick 1");
            assert_eq!(applied.tick, 2);
            assert_eq!(applied, expected);
        }
        DecodedSnapshot::Full(_) => {
            panic!("resume with a retained baseline must send a delta")
        }
    }
    assert!(server.leases().is_empty());
    resumed.send(&ClientMessage::Leave, session);
    let _ = server.poll(Duration::from_millis(20));
    let _ = server.shutdown();
}
