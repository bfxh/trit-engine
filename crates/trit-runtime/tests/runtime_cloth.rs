use trit_cloth::{read_cloth_positions, spawn_cloth, ClothSpec};
use trit_kernel::prelude::*;
use trit_runtime::{
    cloth_world_colliders, ClothCollider, GameState, Runtime, RuntimeCheckpoint, RuntimeError,
    World,
};
use trit_view_adapter::HashBackend;
use trit_world::{Aabb, Capsule};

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

fn floor_world() -> World {
    let mut world = World::new(1_000);
    world.add_static(1, Aabb::new([-500, -100, -500], [500, 0, 500]));
    world
}

fn falling_spec() -> ClothSpec {
    ClothSpec {
        res: 2,
        side_mm: 100,
        height_mm: 100,
        iterations: 8,
        dt_ns: 4_000_000,
        pin_row: false,
        ..ClothSpec::default()
    }
}

fn min_y(positions: &[[i64; 3]]) -> i64 {
    positions.iter().map(|p| p[1]).min().expect("positions")
}

fn run_cloth_layer(world: World, frames: usize) -> Vec<[i64; 3]> {
    let mut runtime = new_runtime();
    let scene = runtime.attach_scene(world);
    assert!(runtime.attach_cloth(scene));
    let entity = spawn_cloth(
        runtime.cloth_scene_mut(scene).expect("cloth scene"),
        &falling_spec(),
    )
    .expect("spawn cloth");
    let mut backend = HashBackend::default();
    for _ in 0..frames {
        runtime
            .advance_owned_dt(&mut backend, STEP)
            .expect("step cloth layer");
    }
    read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap()
}

#[test]
fn world_colliders_cover_bodies_and_statics() {
    let mut world = World::new(1_000);
    world.spawn(1, Aabb::new([-100, -200, -300], [100, 200, 300]), [0; 3], 1);
    world.spawn_capsule_filtered_asset(
        1,
        [500, 0, 0],
        Capsule::new(50, 100),
        [0; 3],
        1,
        1,
        u16::MAX,
        0,
    );
    world.add_static(1, Aabb::new([-500, -100, -500], [500, 0, 500]));
    world.add_static_capsule_asset(1, [0, 500, 0], Capsule::new(25, 50), 0);
    // A degenerate zero-width solid is skipped rather than producing an invalid collider.
    world.add_static(2, Aabb::new([0, 0, 0], [0, 100, 100]));

    let colliders = cloth_world_colliders(&world);
    assert_eq!(colliders.len(), 4, "{colliders:?}");
    assert!(matches!(
        colliders[0],
        ClothCollider::Box { center, half }
            if center == [0.0, 0.0, 0.0] && half == [0.1, 0.2, 0.3]
    ));
    assert!(matches!(
        colliders[1],
        ClothCollider::Capsule { a, b, radius }
            if a == [0.5, -0.1, 0.0] && b == [0.5, 0.1, 0.0] && (radius - 0.05).abs() < 1e-6
    ));
    assert!(matches!(
        colliders[2],
        ClothCollider::Box { center, half }
            if center == [0.0, -0.05, 0.0] && half == [0.5, 0.05, 0.5]
    ));
    assert!(matches!(
        colliders[3],
        ClothCollider::Capsule { a, b, radius }
            if a == [0.0, 0.45, 0.0] && b == [0.0, 0.55, 0.0] && (radius - 0.025).abs() < 1e-6
    ));
}

#[test]
fn rotated_box_body_becomes_exact_obb_collider() {
    let mut world = World::new(1_000);
    let id = world.spawn(1, Aabb::new([-500, -100, -200], [500, 100, 200]), [0; 3], 1);
    let q90_y = [0, 759_250_125, 0, 759_250_125];
    assert!(world.set_body_orientation_q30(1, id, q90_y));
    let stored = world.bodies().next().expect("body").orientation_q30;
    let colliders = cloth_world_colliders(&world);
    assert_eq!(colliders.len(), 1, "{colliders:?}");
    assert!(matches!(
        colliders[0],
        ClothCollider::Obb {
            center,
            half,
            orientation_q30,
        } if center == [0.0, 0.0, 0.0]
            && half == [0.5, 0.1, 0.2]
            && orientation_q30 == stored
    ));
}

#[test]
fn runtime_cloth_couples_to_world_static_colliders() {
    let with_floor = run_cloth_layer(floor_world(), 300);
    let without_floor = run_cloth_layer(World::new(1_000), 300);
    assert!(
        min_y(&with_floor) > -50,
        "floor must hold the cloth above y=0, min_y={}",
        min_y(&with_floor)
    );
    assert!(
        min_y(&without_floor) < -50,
        "without the floor the cloth falls through, min_y={}",
        min_y(&without_floor)
    );
    assert_ne!(with_floor, without_floor);
}

#[test]
fn runtime_cloth_substeps_carry_across_checkpoint() {
    let mut runtime = new_runtime();
    let scene = runtime.attach_scene(floor_world());
    assert!(runtime.attach_cloth(scene));
    let entity = spawn_cloth(
        runtime.cloth_scene_mut(scene).expect("cloth scene"),
        &falling_spec(),
    )
    .expect("spawn cloth");
    let mut backend = HashBackend::default();
    runtime
        .advance_owned_dt(&mut backend, STEP)
        .expect("first frame");
    // 10 ms fixed step against a 4 ms cloth step: two substeps and 2 ms carried.
    let state = runtime.cloth_system(scene).unwrap().state_text();
    assert!(
        state.contains(&format!("pending {entity} 2000000")),
        "{state}"
    );
    for _ in 0..6 {
        runtime
            .advance_owned_dt(&mut backend, STEP)
            .expect("more frames");
    }
    let checkpoint = runtime.checkpoint().to_text();
    assert!(checkpoint.contains("#trit-runtime-cloth"));
    for _ in 0..8 {
        runtime
            .advance_owned_dt(&mut backend, STEP)
            .expect("after checkpoint");
    }
    let after = read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap();

    let mut restored = new_runtime();
    restored
        .restore_checkpoint(RuntimeCheckpoint::from_text(&checkpoint).unwrap())
        .expect("restore");
    for _ in 0..8 {
        restored
            .advance_owned_dt(&mut HashBackend::default(), STEP)
            .expect("replayed");
    }
    let replayed = read_cloth_positions(restored.cloth_scene(scene).unwrap(), entity).unwrap();
    assert_eq!(after, replayed);
    assert_eq!(
        restored.checkpoint().to_text(),
        runtime.checkpoint().to_text()
    );
}

#[test]
fn non_owned_frame_paths_step_cloth_and_surface_errors() {
    let mut runtime = new_runtime();
    let scene = runtime.attach_scene(world());
    assert!(runtime.attach_cloth(scene));
    let entity = spawn_cloth(
        runtime.cloth_scene_mut(scene).expect("cloth scene"),
        &cloth_spec(),
    )
    .expect("spawn cloth");
    let rest = read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap();
    let mut backend = HashBackend::default();

    for _ in 0..3 {
        runtime
            .advance_with_dt(&mut backend, STEP, |_, _| {})
            .expect("logic-only advance");
    }
    let after_logic = read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap();
    assert_ne!(after_logic, rest, "non-owned logic frame must step cloth");

    let outcome = runtime
        .run_frame_with_dt(&mut backend, &[], [0.0, 0.0, 0.0, 1.0], STEP, |_, _| {})
        .expect("rendered frame");
    assert_eq!(outcome.steps, 1);
    let after_render = read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap();
    assert_ne!(
        after_render, after_logic,
        "non-owned rendered frame must step cloth"
    );

    let mut impulse = std::collections::BTreeMap::new();
    impulse.insert("vertex".to_owned(), trit_scene::ComponentValue::Int(999));
    impulse.insert(
        "velocity_mm_s".to_owned(),
        trit_scene::ComponentValue::Vec3i([0, 100, 0]),
    );
    runtime
        .cloth_scene_mut(scene)
        .unwrap()
        .set_component(
            entity,
            trit_cloth::CLOTH_IMPULSE_COMPONENT,
            trit_scene::ComponentValue::Map(impulse),
        )
        .unwrap();
    let before = runtime.cloth_scene(scene).unwrap().to_text();
    let error = runtime
        .advance_with_dt(&mut backend, STEP, |_, _| {})
        .expect_err("invalid cloth must surface from non-owned frame");
    assert!(matches!(error, RuntimeError::Cloth(_)), "{error}");
    assert_eq!(runtime.cloth_scene(scene).unwrap().to_text(), before);
}

#[test]
fn cloth_contact_pushes_world_body_and_replays_deterministically() {
    let mut runtime = new_runtime();
    let mut world = World::new(1_000);
    let body = world.spawn(1, Aabb::new([-400, -200, -400], [400, 200, 400]), [0; 3], 1);
    let scene = runtime.attach_scene(world);
    assert!(runtime.attach_cloth(scene));
    let spec = ClothSpec {
        res: 3,
        side_mm: 600,
        height_mm: 210,
        iterations: 4,
        dt_ns: STEP,
        pin_row: false,
        ..ClothSpec::default()
    };
    spawn_cloth(runtime.cloth_scene_mut(scene).unwrap(), &spec).expect("spawn cloth");
    let mut backend = HashBackend::default();
    for _ in 0..12 {
        runtime.advance_owned_dt(&mut backend, STEP).expect("step");
    }
    let state = runtime
        .world()
        .unwrap()
        .zone(1)
        .unwrap()
        .body(body)
        .expect("body");
    assert!(
        state.velocity_mm_s[1] < 0,
        "falling cloth must push the body downward, velocity={:?}",
        state.velocity_mm_s
    );
    let velocity_before = state.velocity_mm_s;
    let center_before = state.center_mm;
    let proxy = runtime
        .world()
        .unwrap()
        .bodies()
        .find(|body| trit_runtime::is_cloth_proxy_body(body))
        .expect("cloth proxy in integer body table");
    let proxy_id = proxy.id;
    assert_eq!(proxy.layer, trit_runtime::CLOTH_PROXY_LAYER);
    assert_eq!(proxy.mask, 0);
    assert_eq!(proxy.mass, 0);
    assert_eq!(runtime.world().unwrap().body_count(), 2);
    let scene_text = runtime.world().unwrap().to_scene_text();
    assert!(!scene_text.contains(&format!("body 1 {proxy_id} ")));

    let text = runtime.checkpoint().to_text();
    let mut restored = new_runtime();
    restored
        .restore_checkpoint(RuntimeCheckpoint::from_text(&text).expect("parse checkpoint"))
        .expect("restore");
    let mut backend = HashBackend::default();
    for _ in 0..6 {
        runtime.advance_owned_dt(&mut backend, STEP).expect("step");
        restored
            .advance_owned_dt(&mut backend, STEP)
            .expect("restored step");
    }
    let live = runtime
        .world()
        .unwrap()
        .zone(1)
        .unwrap()
        .body(body)
        .unwrap();
    let replay = restored
        .world()
        .unwrap()
        .zone(1)
        .unwrap()
        .body(body)
        .unwrap();
    assert_eq!(
        live.velocity_mm_s, replay.velocity_mm_s,
        "checkpoint must restore two-way cloth coupling exactly"
    );
    assert_eq!(live.center_mm, replay.center_mm);
    assert_ne!(
        live.velocity_mm_s, velocity_before,
        "later cloth contacts continue to exchange momentum"
    );
    assert_ne!(live.center_mm, center_before);
    assert!(restored
        .world()
        .unwrap()
        .bodies()
        .any(|body| body.id == proxy_id && trit_runtime::is_cloth_proxy_body(body)));
    assert!(runtime
        .world()
        .unwrap()
        .bodies()
        .any(|body| body.id == proxy_id && trit_runtime::is_cloth_proxy_body(body)));
}

#[test]
fn surface_attachment_follows_moving_world_body() {
    let mut runtime = new_runtime();
    let mut world = World::new(1_000);
    let body = world.spawn(
        1,
        Aabb::new([-50, 450, -50], [50, 550, 50]),
        [1_000, 0, 0],
        1,
    );
    let scene = runtime.attach_scene(world);
    assert!(runtime.attach_cloth(scene));
    let spec = ClothSpec {
        res: 3,
        side_mm: 300,
        height_mm: 200,
        iterations: 8,
        dt_ns: 3_333_333,
        pin_row: false,
        ..ClothSpec::default()
    };
    let entity = spawn_cloth(runtime.cloth_scene_mut(scene).unwrap(), &spec).expect("cloth");
    let rest = read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap();
    let mut item = std::collections::BTreeMap::new();
    item.insert("vertex".to_owned(), trit_scene::ComponentValue::Int(0));
    item.insert("zone".to_owned(), trit_scene::ComponentValue::Int(1));
    item.insert(
        "body".to_owned(),
        trit_scene::ComponentValue::Int(body as i64),
    );
    item.insert(
        "offset_mm".to_owned(),
        trit_scene::ComponentValue::Vec3i([0, 0, 0]),
    );
    let mut component = std::collections::BTreeMap::new();
    component.insert(
        "stiffness".to_owned(),
        trit_scene::ComponentValue::Float(100_000.0),
    );
    component.insert(
        "items".to_owned(),
        trit_scene::ComponentValue::List(vec![trit_scene::ComponentValue::Map(item)]),
    );
    runtime
        .cloth_scene_mut(scene)
        .unwrap()
        .set_component(
            entity,
            trit_cloth::CLOTH_SURFACE_ATTACHMENTS_COMPONENT,
            trit_scene::ComponentValue::Map(component),
        )
        .expect("set surface attachments");

    let mut backend = HashBackend::default();
    for _ in 0..10 {
        runtime.advance_owned_dt(&mut backend, STEP).expect("step");
    }
    let after = read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap();
    let body_state = runtime
        .world()
        .unwrap()
        .zone(1)
        .unwrap()
        .body(body)
        .unwrap();
    assert!(
        body_state.center_mm[0] > 80,
        "body should move +x, center={:?}",
        body_state.center_mm
    );
    assert!(
        after[0][0] > rest[0][0] + 30,
        "attached vertex must follow the moving body: rest={:?} after={:?} body={:?}",
        rest[0],
        after[0],
        body_state.center_mm
    );

    let text = runtime.checkpoint().to_text();
    let mut restored = new_runtime();
    restored
        .restore_checkpoint(RuntimeCheckpoint::from_text(&text).expect("checkpoint"))
        .expect("restore");
    for _ in 0..4 {
        runtime.advance_owned_dt(&mut backend, STEP).expect("live");
        restored
            .advance_owned_dt(&mut backend, STEP)
            .expect("restored");
    }
    assert_eq!(
        read_cloth_positions(runtime.cloth_scene(scene).unwrap(), entity).unwrap(),
        read_cloth_positions(restored.cloth_scene(scene).unwrap(), entity).unwrap(),
        "surface attachment replay must stay exact across checkpoints"
    );
}
