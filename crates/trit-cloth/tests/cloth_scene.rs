//! Integration tests for the NeDO cloth scene/runtime/replay adapter.

use std::collections::BTreeMap;

use trit_cloth::{
    add_cloth_system, impulse_component, parse_stitch_links, parse_surface_attachments,
    pin_indices_component, pins_component, play_cloth_replay, read_cloth_positions,
    record_cloth_replay, spawn_cloth, spawn_cloth_mesh, spawn_cloth_tet, ClothAttachmentOverride,
    ClothError, ClothSpec, ClothSystem, CLOTH_ATTACHMENTS_COMPONENT, CLOTH_COLLIDERS_COMPONENT,
    CLOTH_IMPULSE_COMPONENT, CLOTH_MESH_COMPONENT, CLOTH_PINS_COMPONENT,
    CLOTH_PIN_INDICES_COMPONENT, CLOTH_POSITIONS_COMPONENT, CLOTH_STITCHES_COMPONENT,
    CLOTH_STITCH_LINKS_COMPONENT, CLOTH_SURFACE_ATTACHMENTS_COMPONENT, CLOTH_TET_COMPONENT,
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
fn scene_runtime_substeps_fixed_dt_and_checkpoint_carries_remainder() {
    let spec = ClothSpec {
        res: 2,
        side_mm: 100,
        height_mm: 100,
        iterations: 2,
        dt_ns: 10_000_000,
        pin_row: false,
        ..ClothSpec::default()
    };
    let mut scene = Scene::new();
    let entity = spawn_cloth(&mut scene, &spec).expect("spawn");
    let mut runtime = SceneRuntime::new(scene, 25_000_000).expect("25 ms scene runtime");
    add_cloth_system(&mut runtime, ClothSystem::default()).expect("add cloth system");

    runtime.step().expect("first 25 ms step");
    let checkpoint = runtime.checkpoint().expect("checkpoint");
    assert!(
        checkpoint
            .system_states()
            .values()
            .any(|state| state.contains("pending ") && state.contains(" 5000000\n")),
        "25 ms against a 10 ms cloth step must carry 5 ms: {:?}",
        checkpoint.system_states()
    );
    runtime.step().expect("second 25 ms step");
    let after_five_substeps = read_cloth_positions(runtime.scene(), entity).expect("positions");

    runtime
        .restore_checkpoint(&checkpoint)
        .expect("restore mid-carry checkpoint");
    runtime.step().expect("replayed 25 ms step");
    assert_eq!(
        read_cloth_positions(runtime.scene(), entity).expect("replayed positions"),
        after_five_substeps,
        "checkpoint must preserve the fractional cloth accumulator"
    );

    let mut reference_scene = Scene::new();
    let reference_id = spawn_cloth(&mut reference_scene, &spec).expect("reference spawn");
    let mut reference = ClothSystem::default();
    for _ in 0..5 {
        reference
            .step_scene(&mut reference_scene)
            .expect("reference step");
    }
    assert_eq!(
        after_five_substeps,
        read_cloth_positions(&reference_scene, reference_id).expect("reference positions")
    );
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
            3 => vec![SceneReplayCommand::SetComponent {
                entity,
                name: CLOTH_STITCHES_COMPONENT.to_owned(),
                value: stitch_component([0, 1, 2], 0.5, 10.0),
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
        report.effects.components_set, 3,
        "three SetComponent commands should be applied"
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

fn box_collider(center_mm: [i64; 3], half_mm: [i64; 3]) -> ComponentValue {
    let mut map = BTreeMap::new();
    map.insert("kind".to_owned(), ComponentValue::Text("box".to_owned()));
    map.insert("center_mm".to_owned(), ComponentValue::Vec3i(center_mm));
    map.insert("half_mm".to_owned(), ComponentValue::Vec3i(half_mm));
    ComponentValue::Map(map)
}

fn obb_collider(center_mm: [i64; 3], half_mm: [i64; 3], q30: [i64; 4]) -> ComponentValue {
    let mut map = BTreeMap::new();
    map.insert("kind".to_owned(), ComponentValue::Text("obb".to_owned()));
    map.insert("center_mm".to_owned(), ComponentValue::Vec3i(center_mm));
    map.insert("half_mm".to_owned(), ComponentValue::Vec3i(half_mm));
    map.insert(
        "orientation_q30".to_owned(),
        ComponentValue::List(q30.into_iter().map(ComponentValue::Int).collect()),
    );
    ComponentValue::Map(map)
}

fn mesh_box_collider() -> ComponentValue {
    let corners = [
        [-500, -100, -500],
        [500, -100, -500],
        [500, 0, -500],
        [-500, 0, -500],
        [-500, -100, 500],
        [500, -100, 500],
        [500, 0, 500],
        [-500, 0, 500],
    ];
    let faces = [
        [0, 1, 2],
        [0, 2, 3],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [1, 2, 6],
        [1, 6, 5],
        [2, 3, 7],
        [2, 7, 6],
        [3, 0, 4],
        [3, 4, 7],
    ];
    let mut map = BTreeMap::new();
    map.insert("kind".to_owned(), ComponentValue::Text("mesh".to_owned()));
    map.insert(
        "vertices_mm".to_owned(),
        ComponentValue::List(corners.into_iter().map(ComponentValue::Vec3i).collect()),
    );
    map.insert(
        "faces".to_owned(),
        ComponentValue::List(faces.into_iter().map(ComponentValue::Vec3i).collect()),
    );
    ComponentValue::Map(map)
}

#[test]
fn scene_obb_and_mesh_colliders_hold_falling_cloth() {
    let spec = ClothSpec {
        res: 2,
        side_mm: 100,
        height_mm: 100,
        iterations: 6,
        dt_ns: 4_000_000,
        pin_row: false,
        ..ClothSpec::default()
    };
    for collider in [
        obb_collider([0, -50, 0], [500, 50, 500], [0, 0, 0, 1 << 30]),
        mesh_box_collider(),
    ] {
        let mut scene = Scene::new();
        let entity = spawn_cloth(&mut scene, &spec).expect("spawn");
        scene
            .set_component(
                entity,
                CLOTH_COLLIDERS_COMPONENT,
                ComponentValue::List(vec![collider]),
            )
            .expect("set collider");
        let mut system = ClothSystem::default();
        for _ in 0..120 {
            system.step_scene(&mut scene).expect("step");
        }
        let positions = read_cloth_positions(&scene, entity).expect("positions");
        let min_y = positions.iter().map(|p| p[1]).min().expect("min y");
        assert!(
            min_y > -50,
            "collider must hold the cloth above the floor, min_y={min_y}"
        );
    }
}

fn mesh_square(rest: &[[i64; 3]]) -> (Vec<[i64; 3]>, Vec<[usize; 3]>) {
    (rest.to_vec(), vec![[0, 1, 2], [0, 2, 3]])
}

#[test]
fn mesh_cloth_with_colliders_checkpoints_and_continues_identically() {
    let spec = ClothSpec {
        iterations: 4,
        dt_ns: 3_333_333,
        pin_row: false,
        ..ClothSpec::default()
    };
    let (rest, faces) = mesh_square(&[
        [-50, 100, -50],
        [50, 100, -50],
        [50, 100, 50],
        [-50, 100, 50],
    ]);
    let mut scene = Scene::new();
    let entity = spawn_cloth_mesh(&mut scene, &spec, &rest, &faces).expect("spawn mesh cloth");
    scene
        .set_component(
            entity,
            CLOTH_PIN_INDICES_COMPONENT,
            pin_indices_component(&[0, 1]),
        )
        .expect("pin indices");
    scene
        .set_component(
            entity,
            CLOTH_COLLIDERS_COMPONENT,
            ComponentValue::List(vec![box_collider([0, -50, 0], [500, 50, 500])]),
        )
        .expect("colliders");
    let mut runtime = SceneRuntime::new(scene, spec.dt_ns).expect("runtime");
    add_cloth_system(&mut runtime, ClothSystem::default()).expect("add cloth system");
    for _ in 0..30 {
        runtime.step().expect("warm-up step");
    }
    let checkpoint = runtime.checkpoint().expect("checkpoint");
    for _ in 0..10 {
        runtime.step().expect("post-checkpoint step");
    }
    let after = read_cloth_positions(runtime.scene(), entity).expect("positions");
    runtime
        .restore_checkpoint(&checkpoint)
        .expect("restore checkpoint");
    for _ in 0..10 {
        runtime.step().expect("replayed step");
    }
    let restored = read_cloth_positions(runtime.scene(), entity).expect("restored positions");
    assert_eq!(
        after, restored,
        "mesh topology must survive state roundtrip"
    );
    // Pinned edge stays at rest height; colliders keep free vertices above ground.
    assert_eq!(restored[0], rest[0]);
    assert_eq!(restored[1], rest[1]);
    for p in &restored[2..] {
        assert!(p[1] > -80, "vertex fell through the box collider: {p:?}");
    }
    // Scene text round-trip with mesh topology and colliders stays deterministic.
    let digest = scene_digest_after_steps(
        &spec,
        &rest,
        &faces,
        &ComponentValue::List(vec![box_collider([0, -50, 0], [500, 50, 500])]),
    );
    assert!(!digest.is_empty());
}

fn scene_digest_after_steps(
    spec: &ClothSpec,
    rest: &[[i64; 3]],
    faces: &[[usize; 3]],
    colliders: &ComponentValue,
) -> String {
    let mut scene = Scene::new();
    let entity = spawn_cloth_mesh(&mut scene, spec, rest, faces).expect("spawn");
    scene
        .set_component(
            entity,
            CLOTH_PIN_INDICES_COMPONENT,
            pin_indices_component(&[0, 1]),
        )
        .expect("pins");
    scene
        .set_component(entity, CLOTH_COLLIDERS_COMPONENT, colliders.clone())
        .expect("colliders");
    let mut scene_text = scene.to_text();
    let mut roundtrip = Scene::from_text(&scene_text).expect("scene text roundtrip");
    scene_text = roundtrip.to_text();
    assert_eq!(scene_text, scene.to_text());
    let entity_roundtrip = roundtrip
        .entities_with_component("cloth")
        .expect("cloth entities")
        .into_iter()
        .next()
        .expect("one cloth");
    let mut a = ClothSystem::default();
    let mut b = ClothSystem::default();
    for _ in 0..6 {
        a.step_scene(&mut scene).expect("step a");
        b.step_scene(&mut roundtrip).expect("step b");
    }
    assert_eq!(
        read_cloth_positions(&scene, entity).expect("a"),
        read_cloth_positions(&roundtrip, entity_roundtrip).expect("b")
    );
    assert_eq!(scene.to_text(), roundtrip.to_text());
    format!("{:?}", digest_scene(&scene))
}

#[test]
fn malformed_mesh_and_collider_are_rejected_without_mutation() {
    let spec = ClothSpec {
        pin_row: false,
        ..test_spec()
    };
    let mut scene = Scene::new();
    let entity = spawn_cloth(&mut scene, &spec).expect("spawn grid cloth for collider test");
    let mut system = ClothSystem::default();
    system.step_scene(&mut scene).expect("initial step");
    let before = scene.to_text();
    let mut bad = BTreeMap::new();
    bad.insert("kind".to_owned(), ComponentValue::Text("sphere".to_owned()));
    bad.insert("center_mm".to_owned(), ComponentValue::Vec3i([0, 0, 0]));
    bad.insert("radius_mm".to_owned(), ComponentValue::Int(0));
    scene
        .set_component(
            entity,
            CLOTH_COLLIDERS_COMPONENT,
            ComponentValue::List(vec![ComponentValue::Map(bad)]),
        )
        .expect("set bad collider");
    let with_bad = scene.to_text();
    assert!(matches!(
        system.step_scene(&mut scene),
        Err(ClothError::Invalid(_))
    ));
    assert_eq!(
        scene.to_text(),
        with_bad,
        "failed validation must not mutate"
    );
    assert_ne!(before, with_bad);

    let mut mesh_scene = Scene::new();
    assert!(spawn_cloth_mesh(
        &mut mesh_scene,
        &spec,
        &[[0, 0, 0], [10, 0, 0], [0, 10, 0]],
        &[[0, 1, 5]],
    )
    .is_err());
    assert!(mesh_scene
        .entities_with_component("cloth")
        .expect("entities")
        .is_empty());
    let _ = CLOTH_PINS_COMPONENT;
}

fn stitch_component(indices: [i64; 3], ratio: f64, stiffness: f64) -> ComponentValue {
    let item = ComponentValue::Map(BTreeMap::from([
        ("indices".to_owned(), ComponentValue::Vec3i(indices)),
        ("ratio".to_owned(), ComponentValue::Float(ratio)),
    ]));
    ComponentValue::Map(BTreeMap::from([
        ("stiffness".to_owned(), ComponentValue::Float(stiffness)),
        ("items".to_owned(), ComponentValue::List(vec![item])),
    ]))
}

fn attachment_component(vertex: i64, target_mm: [i64; 3], stiffness: f64) -> ComponentValue {
    let item = ComponentValue::Map(BTreeMap::from([
        ("vertex".to_owned(), ComponentValue::Int(vertex)),
        ("target_mm".to_owned(), ComponentValue::Vec3i(target_mm)),
    ]));
    ComponentValue::Map(BTreeMap::from([
        ("stiffness".to_owned(), ComponentValue::Float(stiffness)),
        ("items".to_owned(), ComponentValue::List(vec![item])),
    ]))
}

#[test]
fn scene_stitches_and_attachments_drive_cloth_and_checkpoint() {
    let spec = ClothSpec {
        iterations: 8,
        dt_ns: 4_000_000,
        gravity_mm_s2: 0,
        pin_row: false,
        ..ClothSpec::default()
    };
    let rest = [
        [-50, 100, -50],
        [50, 100, -50],
        [50, 100, 50],
        [-50, 100, 50],
        [200, 100, -50],
        [300, 100, -50],
        [300, 100, 50],
        [200, 100, 50],
    ];
    let faces = [[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]];

    let mut baseline_scene = Scene::new();
    let baseline_id =
        spawn_cloth_mesh(&mut baseline_scene, &spec, &rest, &faces).expect("baseline cloth");
    let mut baseline = ClothSystem::default();
    let mut constrained_scene = Scene::new();
    let entity =
        spawn_cloth_mesh(&mut constrained_scene, &spec, &rest, &faces).expect("constrained cloth");
    constrained_scene
        .set_component(
            entity,
            CLOTH_STITCHES_COMPONENT,
            stitch_component([4, 0, 1], 0.5, 50.0),
        )
        .expect("set stitches");
    constrained_scene
        .set_component(
            entity,
            CLOTH_ATTACHMENTS_COMPONENT,
            attachment_component(0, [0, 500, 0], 100.0),
        )
        .expect("set attachments");

    // Scene text round-trips the new components and stays deterministic.
    let text = constrained_scene.to_text();
    let roundtrip = Scene::from_text(&text).expect("scene text roundtrip");
    assert_eq!(roundtrip.to_text(), text);

    let mut system = ClothSystem::default();
    for _ in 0..30 {
        baseline
            .step_scene(&mut baseline_scene)
            .expect("baseline step");
        system.step_scene(&mut constrained_scene).expect("step");
    }
    let base_positions = read_cloth_positions(&baseline_scene, baseline_id).expect("baseline pos");
    let positions = read_cloth_positions(&constrained_scene, entity).expect("constrained pos");
    assert!(
        positions[4][0] < base_positions[4][0] - 10,
        "stitch should pull vertex 4 toward the other layer: base={}, stitched={}",
        base_positions[4][0],
        positions[4][0]
    );
    assert!(
        positions[0][1] > base_positions[0][1] + 20,
        "attachment should lift vertex 0: base={}, attached={}",
        base_positions[0][1],
        positions[0][1]
    );

    // Checkpoint restores both constraints through the scene snapshot.
    let mut runtime = SceneRuntime::new(constrained_scene, spec.dt_ns).expect("runtime");
    add_cloth_system(&mut runtime, ClothSystem::default()).expect("cloth system");
    for _ in 0..5 {
        runtime.step().expect("warmup");
    }
    let checkpoint = runtime.checkpoint().expect("checkpoint");
    for _ in 0..5 {
        runtime.step().expect("post-checkpoint");
    }
    let after = read_cloth_positions(runtime.scene(), entity).expect("after");
    runtime
        .restore_checkpoint(&checkpoint)
        .expect("restore checkpoint");
    for _ in 0..5 {
        runtime.step().expect("restored");
    }
    assert_eq!(
        read_cloth_positions(runtime.scene(), entity).expect("restored pos"),
        after
    );
}

#[test]
fn tet_scene_component_steps_roundtrips_and_checkpoints() {
    let spec = ClothSpec {
        res: 2,
        side_mm: 100,
        height_mm: 100,
        iterations: 4,
        dt_ns: 3_333_333,
        gravity_mm_s2: 9810,
        pin_row: false,
    };
    let rest = [[0, 500, 0], [100, 500, 0], [0, 600, 0], [0, 500, 100]];
    let tets = [[0, 1, 2, 3]];

    let mut scene = Scene::new();
    let entity = spawn_cloth_tet(&mut scene, &spec, &rest, &tets).expect("spawn tet");
    assert!(scene
        .get_component(entity, CLOTH_TET_COMPONENT)
        .expect("tet")
        .is_some());
    assert!(scene
        .get_component(entity, CLOTH_MESH_COMPONENT)
        .expect("mesh")
        .is_none());

    let mut system = ClothSystem::default();
    for _ in 0..6 {
        assert_eq!(system.step_scene(&mut scene).expect("step tet"), 1);
    }
    let stepped = read_cloth_positions(&scene, entity).expect("positions");
    assert!(
        stepped
            .iter()
            .zip(&rest)
            .any(|(after, before)| after[1] < before[1]),
        "tet should fall under gravity"
    );
    assert!(system.state_text().starts_with("trit-cloth-system 4\n"));
    assert!(
        system.state_text().contains(" tet "),
        "state must encode tet topology"
    );

    let text = scene.to_text();
    let mut roundtrip_scene = Scene::from_text(&text).expect("scene text");
    let roundtrip_entity = roundtrip_scene
        .entities_with_component(CLOTH_TET_COMPONENT)
        .expect("tet entities")[0];
    let mut roundtrip_system = ClothSystem::default();
    roundtrip_system
        .load_state_text(&system.state_text())
        .expect("load state");
    for _ in 0..4 {
        system.step_scene(&mut scene).expect("step");
        roundtrip_system
            .step_scene(&mut roundtrip_scene)
            .expect("roundtrip step");
    }
    assert_eq!(
        read_cloth_positions(&scene, entity).expect("a"),
        read_cloth_positions(&roundtrip_scene, roundtrip_entity).expect("b"),
        "tet scene text + state must replay deterministically"
    );

    let mut runtime_scene = Scene::new();
    let runtime_entity =
        spawn_cloth_tet(&mut runtime_scene, &spec, &rest, &tets).expect("runtime tet");
    let mut runtime = SceneRuntime::new(runtime_scene, spec.dt_ns).expect("runtime");
    add_cloth_system(&mut runtime, ClothSystem::default()).expect("system");
    for _ in 0..3 {
        runtime.step().expect("warmup");
    }
    let checkpoint = runtime.checkpoint().expect("checkpoint");
    for _ in 0..4 {
        runtime.step().expect("post");
    }
    let after = read_cloth_positions(runtime.scene(), runtime_entity).expect("after");
    runtime.restore_checkpoint(&checkpoint).expect("restore");
    for _ in 0..4 {
        runtime.step().expect("replay");
    }
    assert_eq!(
        read_cloth_positions(runtime.scene(), runtime_entity).expect("replayed"),
        after,
        "tet checkpoint must restore the exact volumetric state"
    );

    // A single entity cannot be both a triangle and a tetrahedral mesh.
    let mut both_scene = Scene::new();
    let both = spawn_cloth_mesh(
        &mut both_scene,
        &spec,
        &[[0, 0, 0], [100, 0, 0], [0, 100, 0]],
        &[[0, 1, 2]],
    )
    .expect("mesh cloth");
    let tet_component = scene
        .get_component(entity, CLOTH_TET_COMPONENT)
        .expect("get tet")
        .expect("tet component");
    both_scene
        .set_component(both, CLOTH_TET_COMPONENT, tet_component.clone())
        .expect("set conflicting tet");
    let error = ClothSystem::default()
        .step_scene(&mut both_scene)
        .expect_err("must reject mesh + tet");
    assert!(error.to_string().contains("cannot carry both"), "{error}");
}

fn surface_attachment_component(
    vertex: i64,
    zone: i64,
    body: i64,
    offset_mm: [i64; 3],
    stiffness: f64,
) -> ComponentValue {
    let item = ComponentValue::Map(BTreeMap::from([
        ("vertex".to_owned(), ComponentValue::Int(vertex)),
        ("zone".to_owned(), ComponentValue::Int(zone)),
        ("body".to_owned(), ComponentValue::Int(body)),
        ("offset_mm".to_owned(), ComponentValue::Vec3i(offset_mm)),
    ]));
    ComponentValue::Map(BTreeMap::from([
        ("stiffness".to_owned(), ComponentValue::Float(stiffness)),
        ("items".to_owned(), ComponentValue::List(vec![item])),
    ]))
}

#[test]
fn surface_attachments_validate_and_require_runtime_override() {
    let spec = test_spec();
    let valid = surface_attachment_component(0, 1, 7, [10, -20, 30], 50.0);
    let parsed = parse_surface_attachments(&valid, 9).expect("valid surface attachments");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].vertex, 0);
    assert_eq!(parsed[0].zone, 1);
    assert_eq!(parsed[0].body, 7);
    assert_eq!(parsed[0].offset_mm, [10.0, -20.0, 30.0]);
    assert_eq!(parsed[0].stiffness, 50.0);
    assert!(
        parse_surface_attachments(&valid, 0).is_err(),
        "vertex out of range"
    );
    assert!(
        parse_surface_attachments(&surface_attachment_component(0, 0, 7, [0; 3], 50.0), 9).is_err(),
        "zone id must be positive"
    );
    assert!(
        parse_surface_attachments(&surface_attachment_component(0, 1, 0, [0; 3], 50.0), 9).is_err(),
        "body id must be positive"
    );

    let mut scene = Scene::new();
    let entity = spawn_cloth(&mut scene, &spec).expect("cloth");
    scene
        .set_component(entity, CLOTH_SURFACE_ATTACHMENTS_COMPONENT, valid)
        .expect("set surface component");
    let mut system = ClothSystem::default();
    let error = system
        .step_scene(&mut scene)
        .expect_err("surface attachments need resolved targets");
    assert!(
        error
            .to_string()
            .contains("no resolved attachment override"),
        "{error}"
    );

    let mut overrides = BTreeMap::new();
    overrides.insert(
        entity,
        ClothAttachmentOverride {
            indices: vec![0],
            targets: vec![[0.0, 0.2, 0.0]],
            stiffness: 50.0,
        },
    );
    system
        .step_scene_elapsed_with_colliders_and_attachments(&mut scene, spec.dt_ns, &[], &overrides)
        .expect("resolved override steps");

    // Static and body-bound attachments cannot share one entity.
    scene
        .set_component(
            entity,
            CLOTH_ATTACHMENTS_COMPONENT,
            attachment_component(0, [0, 500, 0], 100.0),
        )
        .expect("set static attachments");
    let error = system
        .step_scene_elapsed_with_colliders_and_attachments(&mut scene, spec.dt_ns, &[], &overrides)
        .expect_err("cannot mix static and surface attachments");
    assert!(error.to_string().contains("cannot carry both"), "{error}");
}

fn stitch_links_component(
    vertex: i64,
    target_entity: u64,
    target_pair: [i64; 3],
    ratio: f64,
    stiffness: f64,
) -> ComponentValue {
    let item = ComponentValue::Map(BTreeMap::from([
        ("vertex".to_owned(), ComponentValue::Int(vertex)),
        (
            "target_entity".to_owned(),
            ComponentValue::Int(target_entity as i64),
        ),
        ("target_pair".to_owned(), ComponentValue::Vec3i(target_pair)),
        ("ratio".to_owned(), ComponentValue::Float(ratio)),
    ]));
    ComponentValue::Map(BTreeMap::from([
        ("stiffness".to_owned(), ComponentValue::Float(stiffness)),
        ("items".to_owned(), ComponentValue::List(vec![item])),
    ]))
}

#[test]
fn cross_entity_stitch_links_pull_both_cloths_and_roundtrip() {
    let spec = ClothSpec {
        iterations: 4,
        dt_ns: 4_000_000,
        gravity_mm_s2: 0,
        pin_row: false,
        ..ClothSpec::default()
    };
    let rest_a = [[-100, 100, -50], [0, 100, -50], [-100, 200, -50]];
    let rest_b = [[300, 100, -50], [400, 100, -50], [300, 200, -50]];
    let faces = [[0, 1, 2]];
    let mut baseline = Scene::new();
    let base_a = spawn_cloth_mesh(&mut baseline, &spec, &rest_a, &faces).expect("baseline a");
    let _ = spawn_cloth_mesh(&mut baseline, &spec, &rest_b, &faces).expect("baseline b");

    let mut scene = Scene::new();
    let a = spawn_cloth_mesh(&mut scene, &spec, &rest_a, &faces).expect("a");
    let b = spawn_cloth_mesh(&mut scene, &spec, &rest_b, &faces).expect("b");
    let link = stitch_links_component(0, b.0, [0, 1, 0], 0.5, 0.5);
    assert_eq!(parse_stitch_links(&link, 3).expect("parse").len(), 1);
    scene
        .set_component(a, CLOTH_STITCH_LINKS_COMPONENT, link)
        .expect("set links");
    let text = scene.to_text();
    assert!(text.contains("cloth.stitch_links"));
    let mut roundtrip = Scene::from_text(&text).expect("parse scene");
    let copy_entities = roundtrip
        .entities_with_component("cloth")
        .expect("entities");
    assert_eq!(copy_entities.len(), 2);

    let mut base_system = ClothSystem::default();
    let mut system = ClothSystem::default();
    let mut copy_system = ClothSystem::default();
    for _ in 0..6 {
        base_system
            .step_scene(&mut baseline)
            .expect("baseline step");
        system.step_scene(&mut scene).expect("live step");
        copy_system.step_scene(&mut roundtrip).expect("copy step");
    }
    let base_a_pos = read_cloth_positions(&baseline, base_a).expect("baseline pos");
    let a_pos = read_cloth_positions(&scene, a).expect("a pos");
    let b_pos = read_cloth_positions(&scene, b).expect("b pos");
    assert!(
        a_pos[0][0] > base_a_pos[0][0] + 20,
        "linked A vertex must move toward B: base={} linked={}",
        base_a_pos[0][0],
        a_pos[0][0]
    );
    assert!(
        b_pos[0][0] < 300 - 5,
        "target B edge must receive the opposite correction: {}",
        b_pos[0][0]
    );
    for (live_id, copy_id) in [(a, copy_entities[0]), (b, copy_entities[1])] {
        assert_eq!(
            read_cloth_positions(&scene, live_id).expect("live pos"),
            read_cloth_positions(&roundtrip, copy_id).expect("copy pos"),
            "cross-entity links must replay bit-exactly after scene text round-trip"
        );
    }

    // Structural validation.
    assert!(parse_stitch_links(&stitch_links_component(0, 0, [0, 1, 0], 0.5, 0.5), 3).is_err());
    assert!(parse_stitch_links(&stitch_links_component(0, 2, [0, 0, 0], 0.5, 0.5), 3).is_err());
    assert!(parse_stitch_links(&stitch_links_component(0, 2, [0, 1, 0], 1.5, 0.5), 3).is_err());
    assert!(parse_stitch_links(&stitch_links_component(0, 2, [0, 1, 0], 0.5, 0.0), 3).is_err());

    let mut missing = Scene::new();
    let only = spawn_cloth_mesh(&mut missing, &spec, &rest_a, &faces).expect("only a");
    missing
        .set_component(
            only,
            CLOTH_STITCH_LINKS_COMPONENT,
            stitch_links_component(0, 99, [0, 1, 0], 0.5, 0.5),
        )
        .expect("set missing target");
    let error = ClothSystem::default()
        .step_scene(&mut missing)
        .expect_err("missing target entity");
    assert!(error.to_string().contains("missing entity"), "{error}");
}
