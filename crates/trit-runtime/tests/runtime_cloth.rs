use trit_cloth::{read_cloth_positions, spawn_cloth, ClothSpec};
use trit_kernel::prelude::*;
use trit_runtime::{GameState, Runtime, RuntimeCheckpoint, RuntimeError, World};
use trit_view_adapter::HashBackend;
use trit_world::Aabb;

const STEP: u64 = 10_000_000;

fn new_runtime() -> Runtime {
    let mut graph = FrameGraph::new();
    let root = graph.add_root("Universe", FrameKind::Universe).unwrap();
    Runtime::new(graph, WorldPos::new(root, Vec3Mm::ZERO), 0.2, 89.0)
        .with_fixed_step_ns(STEP)
        .with_state(GameState::Headless)
}

fn world() -> World {
    let mut world = World::new(1_000);
    world.spawn(1, Aabb::new([-100; 3], [100; 3]), [1_000, 0, 0], 1);
    world
}

fn cloth_spec() -> ClothSpec {
    ClothSpec {
        res: 3,
        side_mm: 100,
        height_mm: 100,
        iterations: 4,
        dt_ns: STEP,
        pin_row: false,
        ..ClothSpec::default()
    }
}

#[test]
fn runtime_owns_steps_and_checkpoints_attached_cloth() {
    let mut runtime = new_runtime();
    let scene = runtime.attach_scene(world());
    let removed = runtime.attach_scene(world());
    assert!(runtime.remove_scene(removed).is_some());
    assert!(!runtime.attach_cloth(removed), "stale scene id is rejected");
    assert!(runtime.attach_cloth(scene));
    assert_eq!(runtime.cloth_ids(), vec![scene]);
    let entity = spawn_cloth(
        runtime.cloth_scene_mut(scene).expect("cloth scene"),
        &cloth_spec(),
    )
    .expect("spawn cloth");
    let rest = read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap();

    let mut backend = HashBackend::default();
    for _ in 0..5 {
        runtime.advance_owned_dt(&mut backend, STEP).expect("step");
    }
    let after_five = read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap();
    assert_ne!(after_five, rest, "runtime fixed step should tick cloth");
    assert!(runtime.cloth_system(scene).is_some());

    let text = runtime.checkpoint().to_text();
    assert!(text.contains("#trit-runtime-cloth"));
    let checkpoint = RuntimeCheckpoint::from_text(&text).expect("parse checkpoint");
    assert_eq!(checkpoint.to_text(), text);

    for _ in 0..4 {
        runtime.advance_owned_dt(&mut backend, STEP).expect("step");
    }
    let after = read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap();

    let mut restored = new_runtime();
    restored
        .restore_checkpoint(RuntimeCheckpoint::from_text(&text).unwrap())
        .expect("restore");
    assert_eq!(restored.cloth_ids(), vec![scene]);
    for _ in 0..4 {
        restored
            .advance_owned_dt(&mut HashBackend::default(), STEP)
            .expect("replayed step");
    }
    let replayed = read_cloth_positions(restored.cloth_scene(scene).unwrap(), entity).unwrap();
    assert_eq!(
        after, replayed,
        "cloth state must survive runtime checkpoint"
    );
    assert_eq!(
        restored.checkpoint().to_text(),
        runtime.checkpoint().to_text()
    );
}

#[test]
fn runtime_cloth_validation_error_surfaces_and_recovers() {
    use std::collections::BTreeMap;
    use trit_cloth::CLOTH_IMPULSE_COMPONENT;
    use trit_scene::ComponentValue;

    let mut runtime = new_runtime();
    let scene = runtime.attach_scene(world());
    assert!(runtime.attach_cloth(scene));
    let entity = spawn_cloth(
        runtime.cloth_scene_mut(scene).expect("cloth scene"),
        &cloth_spec(),
    )
    .expect("spawn cloth");
    let mut impulse = BTreeMap::new();
    impulse.insert("vertex".to_owned(), ComponentValue::Int(999));
    impulse.insert(
        "velocity_mm_s".to_owned(),
        ComponentValue::Vec3i([0, 100, 0]),
    );
    runtime
        .cloth_scene_mut(scene)
        .unwrap()
        .set_component(
            entity,
            CLOTH_IMPULSE_COMPONENT,
            ComponentValue::Map(impulse),
        )
        .unwrap();
    let before = runtime.cloth_scene(scene).unwrap().to_text();
    let error = runtime
        .advance_owned_dt(&mut HashBackend::default(), STEP)
        .expect_err("out-of-range impulse must fail");
    assert!(matches!(error, RuntimeError::Cloth(_)), "{error}");
    // Scene text itself was not mutated by validation; fix the impulse and step again.
    assert_eq!(runtime.cloth_scene(scene).unwrap().to_text(), before);
    runtime
        .cloth_scene_mut(scene)
        .unwrap()
        .remove_component(entity, CLOTH_IMPULSE_COMPONENT)
        .unwrap();
    runtime
        .advance_owned_dt(&mut HashBackend::default(), STEP)
        .expect("recovers after removing bad impulse");

    let other_scene = runtime.attach_scene(world());
    assert!(runtime.attach_cloth_with(
        other_scene,
        trit_scene::Scene::new(),
        trit_cloth::ClothSystem::default(),
    ));
    assert_eq!(runtime.cloth_ids().len(), 2);
    assert!(runtime.remove_cloth(scene).is_some());
    assert_eq!(runtime.cloth_ids(), vec![other_scene]);
}
