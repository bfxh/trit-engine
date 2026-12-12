//! The player rule, tested without a renderer or a checker.
//!
//! Every test uses the real `World::tick`, not a fake mover: gravity, the wall
//! stop and the jump height are the solver's answers, not arithmetic repeated in
//! the test.

use trit_game::{PlayerController, PlayerInput};
use trit_spatial::Aabb;
use trit_world::World;

const DT: u64 = 1_000_000_000 / 120;

fn floor_world() -> (World, PlayerController) {
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([-20_000, -500, -20_000], [20_000, 0, 20_000]));
    let player = PlayerController::spawn(&mut world, 1, [0, 0, 0]);
    (world, player)
}

fn tick(world: &mut World, player: &mut PlayerController, input: PlayerInput) {
    assert!(player.step(world, input, DT));
    world.tick(DT);
}

#[test]
fn a_player_falls_and_lands_on_the_floor() {
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([-20_000, -500, -20_000], [20_000, 0, 20_000]));
    let mut player = PlayerController::spawn(&mut world, 1, [0, 1_000, 0]);

    for _ in 0..120 {
        tick(&mut world, &mut player, PlayerInput::default());
    }

    let state = player.state(&world).expect("body");
    assert!(state.grounded, "the floor probe must see the floor");
    assert!(
        (state.center_mm[1] - 450).abs() <= 2,
        "feet should be on the floor, centre y = {}",
        state.center_mm[1]
    );
    assert_eq!(state.velocity_mm_s[1], 0);
}

#[test]
fn a_player_walks_into_a_wall_and_stops() {
    let (mut world, mut player) = floor_world();
    world.add_static(1, Aabb::new([3_000, 0, -1_000], [3_200, 900, 1_000]));

    for _ in 0..10 {
        tick(&mut world, &mut player, PlayerInput::default());
    }
    let start = player.state(&world).expect("body").center_mm[0];
    for _ in 0..180 {
        tick(&mut world, &mut player, PlayerInput::walk(1_000, 0));
    }

    let state = player.state(&world).expect("body");
    assert!(state.center_mm[0] > start + 2_000, "it should have walked");
    assert!(
        state.center_mm[0] + 150 <= 3_001,
        "the box must stop at the wall, x = {}",
        state.center_mm[0]
    );
    assert!(state.grounded);
    let stopped_at = state.center_mm[0];
    for _ in 0..30 {
        tick(&mut world, &mut player, PlayerInput::walk(1_000, 0));
    }
    let after = player.state(&world).expect("body").center_mm[0];
    assert!(
        (after - stopped_at).abs() <= 2,
        "the box must not creep through the wall: {stopped_at} -> {after}"
    );
}

#[test]
fn a_jump_is_one_edge_and_lands_again() {
    let (mut world, mut player) = floor_world();
    for _ in 0..10 {
        tick(&mut world, &mut player, PlayerInput::default());
    }
    let resting = player.state(&world).expect("body").center_mm[1];

    tick(&mut world, &mut player, PlayerInput::jump());
    let mut peak = resting;
    for _ in 0..120 {
        tick(&mut world, &mut player, PlayerInput::default());
        peak = peak.max(player.state(&world).expect("body").center_mm[1]);
    }

    assert!(
        peak > resting + 700,
        "jump height was only {}",
        peak - resting
    );
    let landed = player.state(&world).expect("body");
    assert!(landed.grounded);
    assert!((landed.center_mm[1] - resting).abs() <= 2);

    // Holding jump must not bunny-hop on landing.
    for _ in 0..120 {
        tick(&mut world, &mut player, PlayerInput::jump());
    }
    let held = player.state(&world).expect("body");
    assert!(held.grounded);
    assert!((held.center_mm[1] - resting).abs() <= 2);

    // Release, then press again: a fresh edge jumps.
    tick(&mut world, &mut player, PlayerInput::default());
    tick(&mut world, &mut player, PlayerInput::jump());
    let mut second_peak = resting;
    for _ in 0..30 {
        tick(&mut world, &mut player, PlayerInput::default());
        second_peak = second_peak.max(player.state(&world).expect("body").center_mm[1]);
    }
    assert!(second_peak > resting + 400);
}

#[test]
fn the_runtime_hook_runs_player_before_the_tick_and_camera_after() {
    use trit_kernel::prelude::*;
    use trit_runtime::Runtime;
    use trit_view_adapter::HashBackend;

    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let planet = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");
    let (world, mut player) = floor_world();
    let body = player.body_id();
    let eye_height = player.eye_height_mm();
    let half_y = player.half_mm()[1];
    let mut runtime = Runtime::new(frames, WorldPos::new(planet, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_world(world);
    let mut backend = HashBackend::default();
    let mut moved = false;

    for _ in 0..90 {
        runtime
            .frame_owned_dt_with(
                &mut backend,
                [0.0, 0.0, 0.0, 1.0],
                1,
                DT,
                |scenes, step| {
                    let world = scenes.get_mut(0).expect("scene");
                    assert!(player.step(world, PlayerInput::walk(1_000, 0), step.dt_ns));
                },
                |camera, scenes, _| {
                    let body = scenes
                        .get(0)
                        .and_then(|world| world.zone(1))
                        .and_then(|zone| zone.body(body))
                        .copied()
                        .expect("body");
                    if body.center_mm[0] > 0 {
                        moved = true;
                    }
                    *camera = WorldPos::new(
                        camera.frame,
                        Vec3Mm::new(
                            body.center_mm[0],
                            body.center_mm[1] + (eye_height - half_y),
                            body.center_mm[2],
                        ),
                    );
                },
            )
            .expect("frame");
    }

    assert!(moved, "after_tick must see the body moved by this tick");
    let world = runtime.world().expect("world");
    let body = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert!(body.center_mm[0] > 1_000);
    assert_eq!(runtime.camera().local_mm.x, body.center_mm[0]);
    assert_eq!(
        runtime.camera().local_mm.y,
        body.center_mm[1] + (eye_height - half_y)
    );
}

#[test]
fn two_scenes_drive_two_players_in_one_frame() {
    use trit_kernel::prelude::*;
    use trit_runtime::Runtime;
    use trit_view_adapter::HashBackend;
    use trit_world::WorldSet;

    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let planet = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");

    let mut set = WorldSet::new();
    let mut players = Vec::new();
    for _ in 0..2 {
        let (world, player) = floor_world();
        set.add(world);
        players.push(player);
    }
    let mut runtime = Runtime::new(frames, WorldPos::new(planet, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_scenes(set);
    let mut backend = HashBackend::default();

    for _ in 0..60 {
        runtime
            .frame_owned_dt_with(
                &mut backend,
                [0.0, 0.0, 0.0, 1.0],
                1,
                DT,
                |scenes, step| {
                    for (index, player) in players.iter_mut().enumerate() {
                        let world = scenes.get_mut(index).expect("scene");
                        assert!(player.step(world, PlayerInput::walk(1_000, 0), step.dt_ns));
                    }
                },
                |_, _, _| {},
            )
            .expect("frame");
    }

    for (index, player) in players.iter().enumerate() {
        let world = runtime.scene_at(index).expect("scene");
        let x = player.state(world).expect("body").center_mm[0];
        assert!(x > 500, "scene {index} player did not move: x = {x}");
    }
}
