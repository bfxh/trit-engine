//! Integration tests for the NeDO cloth scene/runtime/replay adapter.

use trit_cloth::{
    add_cloth_system, impulse_component, pins_component, play_cloth_replay, read_cloth_positions,
    record_cloth_replay, spawn_cloth, ClothError, ClothSpec, ClothSystem, CLOTH_IMPULSE_COMPONENT,
    CLOTH_PINS_COMPONENT, CLOTH_POSITIONS_COMPONENT,
};
use trit_replay::{digest_scene, SceneReplay, SceneReplayCommand};
use trit_scene::{ComponentValue, Scene};
use trit_scene_runtime::SceneRuntime;

fn test_spec() -> ClothSpec {
    ClothSpec {
        res: 3,
        side_mm: 100,
        height_mm: 100,
        iterations: 4,
        dt_ns: 3_333_333,
        gravity_mm_s2: 9810,
        pin_row: true,
    }
}

#[test]
fn scene_text_roundtrip_steps_identically() {
    let spec = test_spec();
    let mut scene_a = Scene::new();
    let entity_a = spawn_cloth(&mut scene_a, &spec).expect("spawn cloth");
    let text = scene_a.to_text();
    let mut scene_b = Scene::from_text(&text).expect("scene text round-trip");
    let entity_b = scene_b
        .entities_with_component("cloth")
        .expect("cloth entity")
        .into_iter()
        .next()
        .expect("one cloth");

    let mut system_a = ClothSystem::default();
    let mut system_b = ClothSystem::default();
    let rest = read_cloth_positions(&scene_a, entity_a).expect("rest positions");
    for _ in 0..3 {
        assert_eq!(system_a.step_scene(&mut scene_a).expect("step a"), 1);
        assert_eq!(system_b.step_scene(&mut scene_b).expect("step b"), 1);
    }
    let positions_a = read_cloth_positions(&scene_a, entity_a).expect("positions a");
    let positions_b = read_cloth_positions(&scene_b, entity_b).expect("positions b");
    assert_eq!(
        positions_a, positions_b,
        "scene text round-trip must be deterministic"
    );
    assert_eq!(
        scene_a.to_text(),
        scene_b.to_text(),
        "canonical scene text must stay identical"
    );
    assert_ne!(positions_a, rest, "gravity should move the cloth");
    // Pinned row (i * res) keeps its rest height; interior vertices drop.
    for i in 0..3 {
        let pin = i * 3;
        assert_eq!(positions_a[pin], rest[pin], "pin {pin} must stay anchored");
    }
    let free = 3 * 3 - 1;
    assert!(
        positions_a[free][1] < rest[free][1],
        "free corner should fall: rest y {} stepped y {}",
        rest[free][1],
        positions_a[free][1]
    );
}

#[test]
fn runtime_schedules_cloth_and_checkpoint_restores_state() {
    let spec = test_spec();
    let mut scene = Scene::new();
    let entity = spawn_cloth(&mut scene, &spec).expect("spawn cloth");
    let mut runtime = SceneRuntime::new(scene, spec.dt_ns).expect("runtime");
    add_cloth_system(&mut runtime, ClothSystem::default()).expect("add cloth system");

    runtime.step().expect("step 1");
    runtime.step().expect("step 2");
    let checkpoint = runtime.checkpoint().expect("checkpoint");
    runtime.step().expect("step 3");
    let after_three = read_cloth_positions(runtime.scene(), entity).expect("positions");

    runtime
        .restore_checkpoint(&checkpoint)
        .expect("restore checkpoint");
    runtime.step().expect("step 3 restored");
    let replayed = read_cloth_positions(runtime.scene(), entity).expect("positions restored");
    assert_eq!(
        after_three, replayed,
        "checkpoint must restore solver history, velocity and frame exactly"
    );

    // Out-of-range pin targets are rejected and leave scene and system intact.
    let text_before = runtime.scene().to_text();
    let bad_pins = ComponentValue::List(vec![ComponentValue::Vec3i([0, 0, 0])]);
    runtime
        .scene_mut()
        .set_component(entity, CLOTH_PINS_COMPONENT, bad_pins)
        .expect("set bad pins");
    let text_with_bad = runtime.scene().to_text();
    assert!(matches!(
        runtime.step(),
        Err(trit_scene_runtime::SceneRuntimeError::SystemFailed { .. })
    ));
    // Runtime rolls scene edits back to the pre-step state.
    assert_eq!(text_with_bad, runtime.scene().to_text());
    assert_ne!(text_before, text_with_bad);
}

#[test]
fn scene_replay_reproduces_pin_and_impulse_commands() {
    let spec = test_spec();
    let mut scene = Scene::new();
    let entity = spawn_cloth(&mut scene, &spec).expect("spawn cloth");
    let rest = read_cloth_positions(&scene, entity).expect("rest");
    let mut lifted = Vec::new();
    for i in 0..spec.res as usize {
        lifted.push(rest[i * spec.res as usize]);
    }
    for target in &mut lifted {
        target[1] += 20;
    }
    let lifted = pins_component(&lifted);
    let impulse_vertex = spec.vertex_count() - 1;
    let impulse = impulse_component(impulse_vertex, [0, 3000, 0]);

    let mut recording_system = ClothSystem::default();
    let replay = record_cloth_replay(
        &mut scene,
        &mut recording_system,
        spec.dt_ns,
        4,
        |frame, _scene| match frame {
            1 => vec![SceneReplayCommand::SetComponent {
                entity,
                name: CLOTH_PINS_COMPONENT.to_owned(),
                value: lifted.clone(),
            }],
            2 => vec![SceneReplayCommand::SetComponent {
                entity,
                name: CLOTH_IMPULSE_COMPONENT.to_owned(),
                value: impulse.clone(),
            }],
            _ => Vec::new(),
        },
    )
    .expect("record cloth replay");
    assert_eq!(replay.frames().len(), 4);
    let final_positions = read_cloth_positions(&scene, entity).expect("final");
    let final_digest = digest_scene(&scene);
    // The one-shot impulse component must be consumed by its step.
    assert!(scene
        .get_component(entity, CLOTH_IMPULSE_COMPONENT)
        .expect("read impulse")
        .is_none());

    let bytes = replay.to_bytes();
    let decoded = SceneReplay::from_bytes(&bytes).expect("decode replay bytes");
    let mut playback_system = ClothSystem::default();
    let report = play_cloth_replay(&decoded, &mut playback_system).expect("play replay");
    assert!(report.is_clean(), "replay must be clean: {report:?}");
    assert_eq!(report.frames_played, 4);
    assert_eq!(report.final_digest, final_digest);
    assert_eq!(
        report.effects.components_set, 2,
        "two SetComponent commands should be applied"
    );
    assert_eq!(final_positions.len(), spec.vertex_count());
}

#[test]
fn invalid_spec_and_impulse_are_rejected_before_mutation() {
    let spec = test_spec();
    let mut scene = Scene::new();
    let entity = spawn_cloth(&mut scene, &spec).expect("spawn cloth");
    let mut system = ClothSystem::default();
    system.step_scene(&mut scene).expect("initial step");
    let before = scene.to_text();

    let bad_impulse = ComponentValue::Map(
        [(
            "vertex".to_owned(),
            ComponentValue::Int(spec.vertex_count() as i64),
        )]
        .into_iter()
        .collect(),
    );
    scene
        .set_component(entity, CLOTH_IMPULSE_COMPONENT, bad_impulse)
        .expect("set bad impulse");
    let with_bad = scene.to_text();
    let error = system.step_scene(&mut scene).expect_err("must reject");
    assert!(matches!(error, ClothError::Invalid(_)));
    assert_eq!(
        scene.to_text(),
        with_bad,
        "failed step must not touch the scene"
    );

    let mut bad_spec = spec;
    bad_spec.res = 1;
    assert!(bad_spec.to_component().is_err());
    let mut wrong_type = ClothSpec::default().to_component().expect("component");
    if let ComponentValue::Map(map) = &mut wrong_type {
        map.insert("dt_ns".to_owned(), ComponentValue::Text("fast".to_owned()));
    }
    assert!(ClothSpec::from_component(&wrong_type).is_err());

    // Recover by removing the bad directive; original state is still usable.
    scene
        .remove_component(entity, CLOTH_IMPULSE_COMPONENT)
        .expect("remove impulse");
    assert_ne!(before, with_bad);
    system.step_scene(&mut scene).expect("recover");
    let _ = CLOTH_POSITIONS_COMPONENT;
}
