//! Loopback tests of generic kinematic entity prediction and rollback on the
//! scene client and the matching `KinematicInputHandler` server handler.

mod common;
mod scene_common;

use std::time::Duration;

use common::*;
use scene_common::*;
use trit_netcode::{EntityKinematicState, EntityMoveInput, Predictable, RollbackError};
use trit_netsvc::{KinematicInputHandler, SceneClientId, SceneNetError, ScenePredictionConfig};
use trit_scene::{ComponentValue, EntityId, Transform};
use trit_scene_runtime::SceneRuntime;

#[test]
fn kinematic_prediction_replays_partial_acks_and_converges() {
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
    .expect("alice joins with prediction");
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    // The first snapshot containing the entity initializes the predictor.
    assert_eq!(client.predicted_center_mm(), Some([0, 0, 0]));
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    assert_eq!(client.pending_len(), 0);
    assert_eq!(client.acked_input_seq(), 0);

    // Input 1: predicted locally, immediately ahead of the replicated state.
    assert_eq!(client.predict_velocity([60_000, 0, 0]).unwrap(), 1);
    assert_eq!(client.predicted_center_mm(), Some([1000, 0, 0]));
    assert_eq!(
        replicated_translation(client.replicated(), entity),
        Some([0, 0, 0])
    );
    assert_eq!(client.pending_len(), 1);
    assert_eq!(client.predictor().unwrap().pending_seqs(), vec![1]);

    // The server processes input 1 only.
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 1 && s.stats().command_acks == 1
    }));
    assert_eq!(entity_translation(server.runtime(), entity), [1000, 0, 0]);
    assert_eq!(server.client(owner).unwrap().last_input_seq, 1);

    // Tick 1 builds the snapshot acknowledging input 1; the client has not
    // polled yet.
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.snapshot_delta, 1);

    // Input 2 is predicted before the tick-1 snapshot is applied, so the
    // client holds pending [1, 2] at reconciliation time while the snapshot
    // only acknowledges input 1.
    assert_eq!(client.predict_velocity([120_000, 0, 0]).unwrap(), 2);
    assert_eq!(client.predicted_center_mm(), Some([3000, 0, 0]));
    assert_eq!(client.pending_len(), 2);

    // Poll: the client receives CommandAck(1) and snapshot tick 1 with
    // acked_input_seq = 1.
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 1
    }));
    assert_eq!(client.tick(), 1);
    assert_eq!(client.replicated().tick, 1);
    assert_eq!(
        replicated_translation(client.replicated(), entity),
        Some([1000, 0, 0])
    );
    assert_eq!(
        replicated_component(client.replicated(), entity, "velocity_mm_s"),
        Some(&ComponentValue::Vec3i([60_000, 0, 0]))
    );
    assert_eq!(client.acked_input_seq(), 1);
    assert_eq!(client.last_ack_sent_tick(), Some(1));
    let ack = client.last_command_ack().expect("command ack 1");
    assert_eq!(ack.seq, 1);
    assert!(ack.accepted);
    assert_eq!(ack.error, None);

    // Partial acknowledgement: input 1 dropped, input 2 replayed from the
    // authoritative baseline; the prediction is unchanged (no misprediction).
    let reconcile = *client.last_reconcile().expect("partial reconcile");
    assert_eq!(reconcile.acked_seq, 1);
    assert_eq!(reconcile.replayed_inputs, 1);
    assert!(!reconcile.mispredicted);
    assert_eq!(reconcile.previous_tick, 2);
    assert_eq!(reconcile.corrected_tick, 2);
    assert_eq!(client.predicted_center_mm(), Some([3000, 0, 0]));
    assert_eq!(client.visual_center_mm(), Some([3000, 0, 0]));
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    assert_eq!(client.pending_len(), 1);
    assert_eq!(client.predictor().unwrap().pending_seqs(), vec![2]);
    assert_ne!(
        client.predicted_center_mm().unwrap(),
        replicated_translation(client.replicated(), entity).unwrap(),
        "with input 2 unacknowledged the local prediction is ahead"
    );

    // The server now processes input 2; the handler integrates from [1000]
    // to [3000].
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 2 && s.stats().command_acks == 2 && s.stats().acks == 2
    }));
    assert_eq!(entity_translation(server.runtime(), entity), [3000, 0, 0]);
    let info = server.client(owner).unwrap();
    assert_eq!(info.last_input_seq, 2);
    assert_eq!(info.acked_tick, Some(1));

    // Tick 2 acknowledges both inputs; the replayed state equals the
    // authoritative state exactly.
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.snapshot_delta, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 2
    }));
    let reconcile = *client.last_reconcile().expect("final reconcile");
    assert_eq!(reconcile.acked_seq, 2);
    assert_eq!(reconcile.replayed_inputs, 0);
    assert!(!reconcile.mispredicted);
    assert_eq!(reconcile.corrected_tick, 2);
    assert_eq!(client.predicted_center_mm(), Some([3000, 0, 0]));
    assert_eq!(
        replicated_translation(client.replicated(), entity),
        Some([3000, 0, 0])
    );
    assert_eq!(
        replicated_component(client.replicated(), entity, "velocity_mm_s"),
        Some(&ComponentValue::Vec3i([120_000, 0, 0]))
    );
    assert_eq!(
        client.predicted_center_mm(),
        replicated_translation(client.replicated(), entity)
    );
    assert_eq!(client.visual_center_mm(), Some([3000, 0, 0]));
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    assert_eq!(client.pending_len(), 0);
    assert_eq!(client.acked_input_seq(), 2);
    let ack = client.last_command_ack().expect("command ack 2");
    assert_eq!(ack.seq, 2);
    assert!(ack.accepted);
}

#[test]
fn modified_and_dropped_server_inputs_are_mispredicted_and_corrected() {
    let id = test_identity();
    let (runtime, entity) = kinematic_runtime(SCENE_DT_NS);
    // The server handler changes 60_000 mm/s into 30_000 mm/s and silently
    // drops 150_000 mm/s while still reporting success.
    let handler = move |runtime: &mut SceneRuntime,
                        _client: SceneClientId,
                        _seq: u64,
                        payload: &ComponentValue|
          -> Result<(), String> {
        let requested = trit_netsvc::parse_kinematic_velocity(payload)?;
        let applied = if requested[0] == 60_000 {
            [30_000, 0, 0]
        } else if requested[0] == 150_000 {
            return Ok(());
        } else {
            requested
        };
        let transform = runtime
            .scene()
            .transform(entity)
            .map_err(|error| error.to_string())?;
        let mut state = EntityKinematicState::new(transform.translation_mm, [0; 3]);
        state
            .advance(&EntityMoveInput::new(applied), SCENE_DT_NS)
            .map_err(|error| error.to_string())?;
        let updated = Transform::from_trs(
            state.position_mm,
            transform.rotation_q30,
            transform.scale_q16,
        );
        runtime
            .scene_mut()
            .set_transform(entity, updated)
            .map_err(|error| error.to_string())?;
        runtime
            .scene_mut()
            .set_component(entity, "velocity_mm_s", ComponentValue::Vec3i(applied))
            .map_err(|error| error.to_string())?;
        Ok(())
    };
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
    .expect("alice joins with prediction");
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    // Predicted step: 60_000 mm/s * 16_666_666 ns -> +1000 mm locally, but
    // the server applies half the speed -> +500 mm.
    assert_eq!(client.predict_velocity([60_000, 0, 0]).unwrap(), 1);
    assert_eq!(client.predicted_center_mm(), Some([1000, 0, 0]));
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 1 && s.stats().command_acks == 1
    }));
    assert_eq!(entity_translation(server.runtime(), entity), [500, 0, 0]);
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 1
    }));
    let reconcile = *client
        .last_reconcile()
        .expect("reconcile after modified input");
    assert_eq!(reconcile.acked_seq, 1);
    assert_eq!(reconcile.replayed_inputs, 0);
    assert!(
        reconcile.mispredicted,
        "modified server input must be detected"
    );
    assert_eq!(reconcile.corrected_tick, 1);
    assert_eq!(client.predicted_center_mm(), Some([500, 0, 0]));
    assert_eq!(
        replicated_translation(client.replicated(), entity),
        Some([500, 0, 0])
    );
    assert_eq!(
        replicated_component(client.replicated(), entity, "velocity_mm_s"),
        Some(&ComponentValue::Vec3i([30_000, 0, 0]))
    );
    assert_eq!(client.correction_mm(), [500, 0, 0]);
    assert_eq!(client.visual_center_mm(), Some([1000, 0, 0]));
    assert_eq!(client.pending_len(), 0);
    // Decay halves toward zero; clear snaps the visual centre onto the
    // predicted centre.
    assert_eq!(client.decay_correction(), [250, 0, 0]);
    assert_eq!(client.visual_center_mm(), Some([750, 0, 0]));
    assert_eq!(client.decay_correction(), [125, 0, 0]);
    client.clear_correction();
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    assert_eq!(client.visual_center_mm(), client.predicted_center_mm());
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 2));

    // Second input: predicted +2500 mm from [500] -> [3000], but the server
    // handler silently drops it (CommandAck still reports accepted).
    assert_eq!(client.predict_velocity([150_000, 0, 0]).unwrap(), 2);
    assert_eq!(client.predicted_center_mm(), Some([3000, 0, 0]));
    assert_eq!(client.pending_len(), 1);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 2 && s.stats().command_acks == 2 && s.stats().acks == 2
    }));
    assert_eq!(entity_translation(server.runtime(), entity), [500, 0, 0]);
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 2
    }));
    let ack = client.last_command_ack().expect("command ack 2");
    assert_eq!(ack.seq, 2);
    assert!(ack.accepted);
    let reconcile = *client
        .last_reconcile()
        .expect("reconcile after dropped input");
    assert_eq!(reconcile.acked_seq, 2);
    assert_eq!(reconcile.replayed_inputs, 0);
    assert!(
        reconcile.mispredicted,
        "dropped server input must be detected"
    );
    assert_eq!(client.predicted_center_mm(), Some([500, 0, 0]));
    assert_eq!(client.visual_center_mm(), Some([3000, 0, 0]));
    assert_eq!(client.correction_mm(), [2500, 0, 0]);
    assert_eq!(client.pending_len(), 0);
    client.clear_correction();
    assert_eq!(client.visual_center_mm(), Some([500, 0, 0]));
}

#[test]
fn prediction_is_not_ready_when_unconfigured_or_entity_missing() {
    let id = test_identity();
    let runtime = new_scene_runtime(SCENE_DT_NS);
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(50),
        Box::new(trit_netsvc::ResourceInputHandler::new()),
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
    .expect("plain client joins");
    assert_eq!(client.predicted_center_mm(), None);
    match client.predict_velocity([1, 0, 0]) {
        Err(SceneNetError::PredictionNotReady(detail)) => {
            assert!(
                detail.contains("not configured"),
                "unexpected detail: {detail}"
            );
        }
        other => panic!("expected PredictionNotReady, got {other:?}"),
    }
    assert_eq!(client.pending_len(), 0);

    // Prediction configured for entity id 1, which does not exist yet.
    let entity = EntityId::new(1).unwrap();
    let prediction = ScenePredictionConfig::new(entity, SCENE_DT_NS).unwrap();
    let runtime = new_scene_runtime(SCENE_DT_NS);
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(50),
        Box::new(trit_netsvc::ResourceInputHandler::new()),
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
    .expect("predicting client joins");
    assert_eq!(client.predicted_center_mm(), None);
    assert_eq!(client.pending_len(), 0);
    match client.predict_velocity([60_000, 0, 0]) {
        Err(SceneNetError::PredictionNotReady(detail)) => {
            assert!(
                !detail.contains("not configured"),
                "unexpected detail: {detail}"
            );
            assert!(
                detail.contains("not present"),
                "unexpected detail: {detail}"
            );
        }
        other => panic!("expected PredictionNotReady, got {other:?}"),
    }
    assert_eq!(client.pending_len(), 0);

    // The entity appears in a later snapshot: the predictor is initialized
    // from that snapshot and prediction works with sequence 1.
    let spawned = server.runtime_mut().scene_mut().spawn();
    assert_eq!(spawned, entity);
    server
        .runtime_mut()
        .scene_mut()
        .set_transform(entity, Transform::from_translation([40, 0, 0]))
        .unwrap();
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 1
    }));
    assert_eq!(client.predicted_center_mm(), Some([40, 0, 0]));
    assert_eq!(client.visual_center_mm(), Some([40, 0, 0]));
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    assert_eq!(client.pending_len(), 0);
    assert_eq!(client.predict_velocity([60_000, 0, 0]).unwrap(), 1);
    assert_eq!(client.predicted_center_mm(), Some([1040, 0, 0]));
    assert_eq!(client.pending_len(), 1);
}

#[test]
fn prediction_pending_overflow_and_entity_removed_from_snapshot() {
    let id = test_identity();
    let (runtime, entity) = kinematic_runtime(SCENE_DT_NS);
    let owner = SceneClientId::new(1).unwrap();
    let handler = KinematicInputHandler::new(SCENE_DT_NS, move |client| {
        (client == owner).then_some(entity)
    })
    .unwrap();
    let mut prediction = ScenePredictionConfig::new(entity, SCENE_DT_NS).unwrap();
    prediction.max_pending = 1;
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
    .expect("alice joins with prediction");
    assert_eq!(client.predicted_center_mm(), Some([0, 0, 0]));

    // First prediction fills the single pending slot.
    assert_eq!(client.predict_velocity([60_000, 0, 0]).unwrap(), 1);
    assert_eq!(client.pending_len(), 1);
    assert_eq!(client.predicted_center_mm(), Some([1000, 0, 0]));

    // Second prediction overflows the pending queue: clear error, nothing
    // changes locally and nothing extra is sent.
    let error = client
        .predict_velocity([60_000, 0, 0])
        .expect_err("pending overflow must fail");
    assert!(
        matches!(
            error,
            SceneNetError::Rollback(RollbackError::PendingOverflow { limit: 1 })
        ),
        "unexpected error: {error:?}"
    );
    assert_eq!(client.pending_len(), 1);
    assert_eq!(client.predictor().unwrap().pending_seqs(), vec![1]);
    assert_eq!(client.predicted_center_mm(), Some([1000, 0, 0]));
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 1 && s.stats().command_acks == 1
    }));
    let idle = server.poll(Duration::from_millis(30)).unwrap();
    assert_eq!(idle.inputs, 0);
    assert_eq!(server.stats().inputs, 1);

    // The tick acknowledges seq 1 and drains the pending queue.
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 1
    }));
    assert_eq!(client.pending_len(), 0);
    assert_eq!(client.acked_input_seq(), 1);
    assert_eq!(client.predicted_center_mm(), Some([1000, 0, 0]));
    assert_eq!(client.last_reconcile().unwrap().replayed_inputs, 0);
    assert!(!client.last_reconcile().unwrap().mispredicted);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 2));

    // The entity is despawned on the server; the next snapshot lacks it and
    // the client discards the predictor with a clear error afterwards.
    server.runtime_mut().scene_mut().despawn(entity);
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 2
    }));
    assert_eq!(client.tick(), 2);
    assert!(client.entity_components(entity).is_none());
    assert_eq!(client.predicted_center_mm(), None);
    assert_eq!(client.visual_center_mm(), None);
    assert_eq!(client.pending_len(), 0);
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    match client.predict_velocity([60_000, 0, 0]) {
        Err(SceneNetError::PredictionNotReady(detail)) => {
            assert!(
                detail.contains("not present"),
                "unexpected detail: {detail}"
            );
        }
        other => panic!("expected PredictionNotReady, got {other:?}"),
    }
}
