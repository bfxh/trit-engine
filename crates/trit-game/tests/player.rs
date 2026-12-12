//! The player rule, tested without a renderer or a checker.
//!
//! Every test uses the real `World::tick`, not a fake mover: gravity, the wall
//! stop and the jump height are the solver's answers, not arithmetic repeated in
//! the test.

use trit_game::{PlayerController, PlayerInput, PlayerKeyMap, PlayerMotion};
use trit_spatial::{Aabb, Capsule, Shape};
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
fn a_player_steps_onto_a_300_mm_lip_without_jumping() {
    let (mut world, mut player) = floor_world();
    // A 300 mm-high step starts where the player's front face stops.
    world.add_static(1, Aabb::new([1_000, 0, -1_000], [4_000, 300, 1_000]));

    for i in 0..180 {
        tick(&mut world, &mut player, PlayerInput::walk(1_000, 0));
        if i % 20 == 0 {
            eprintln!("stair {i}: {:?}", player.state(&world));
        }
    }
    let state = player.state(&world).expect("body");
    assert!(
        state.center_mm[0] > 1_500,
        "the player never got onto the step: x = {}",
        state.center_mm[0]
    );
    assert!(
        (state.center_mm[1] - 750).abs() <= 2,
        "feet should be on the 300 mm step, centre y = {}",
        state.center_mm[1]
    );
    assert!(state.grounded);
    assert_eq!(state.motion, PlayerMotion::Walk);
}

#[test]
fn a_player_is_a_capsule_and_crouch_shortens_the_segment() {
    let (mut world, mut player) = floor_world();
    assert_eq!(
        player.state(&world).expect("body").shape,
        Shape::Capsule(Capsule::new(150, 300))
    );

    tick(
        &mut world,
        &mut player,
        PlayerInput::default().with_crouch(),
    );
    let crouched = player.state(&world).expect("body");
    assert_eq!(crouched.half_mm, [150, 250, 150]);
    assert_eq!(
        crouched.shape,
        Shape::Capsule(Capsule::new(150, 100)),
        "500 mm capsule: radius 150, segment half-height 100"
    );

    tick(&mut world, &mut player, PlayerInput::default());
    let standing = player.state(&world).expect("body");
    assert_eq!(standing.half_mm, [150, 450, 150]);
    assert_eq!(standing.shape, Shape::Capsule(Capsule::new(150, 300)));
}

#[test]
fn a_player_crouches_under_a_ceiling_and_stands_only_when_clear() {
    let (mut world, mut player) = floor_world();
    // A 650 mm clearance: the 900 mm standing box cannot pass, the 500 mm
    // crouching box can.
    world.add_static(1, Aabb::new([800, 650, -2_000], [3_000, 800, 2_000]));

    for _ in 0..20 {
        tick(&mut world, &mut player, PlayerInput::default());
    }
    let standing = player.state(&world).expect("body");
    assert_eq!(standing.motion, PlayerMotion::Idle);

    for _ in 0..180 {
        tick(
            &mut world,
            &mut player,
            PlayerInput::walk(1_000, 0).with_crouch(),
        );
    }
    let crouched = player.state(&world).expect("body");
    assert!(crouched.center_mm[0] > 1_000, "crouch must still walk");
    assert_eq!(crouched.half_mm, [150, 250, 150]);
    assert_eq!(crouched.motion, PlayerMotion::Crouch);

    // Release crouch while under the ceiling: the taller box would intersect it,
    // so the controller must stay short instead of clipping through.
    for _ in 0..5 {
        tick(&mut world, &mut player, PlayerInput::default());
    }
    let blocked = player.state(&world).expect("body");
    assert_eq!(
        blocked.half_mm,
        [150, 250, 150],
        "standing under a 650 mm ceiling must be refused"
    );
    assert!(player.crouched());

    // Walk back out, then release crouch: now the same request succeeds.
    for _ in 0..180 {
        tick(
            &mut world,
            &mut player,
            PlayerInput::walk(-1_000, 0).with_crouch(),
        );
    }
    for _ in 0..5 {
        tick(&mut world, &mut player, PlayerInput::default());
    }
    let stood = player.state(&world).expect("body");
    assert_eq!(stood.half_mm, [150, 450, 150]);
    assert!(!player.crouched());
    assert_eq!(stood.motion, PlayerMotion::Idle);
}

#[test]
fn a_floor_corner_outside_the_round_foot_is_not_ground() {
    let mut world = World::new(2_000);
    // Under the AABB probe's corner, but outside the bottom hemisphere. The
    // spawn point is the feet corner, so the body centre is (150, 450, 150).
    world.add_static(1, Aabb::new([290, -10, 290], [300, 0, 300]));
    let player = PlayerController::spawn(&mut world, 1, [0, 0, 0]);

    let state = player.state(&world).expect("body");
    assert!(
        !state.grounded,
        "a corner under the envelope is not under the round foot"
    );
}

#[test]
fn a_ceiling_corner_the_box_hits_does_not_block_standing() {
    let (mut world, mut player) = floor_world();
    for _ in 0..5 {
        tick(
            &mut world,
            &mut player,
            PlayerInput::default().with_crouch(),
        );
    }
    assert!(player.crouched());

    // The standing AABB would hit this block at x 290..300, y 880..900, but
    // the capsule's top hemisphere passes 41 mm clear of its nearest corner.
    world.add_static(1, Aabb::new([290, 880, -500], [450, 900, 500]));
    for _ in 0..5 {
        tick(&mut world, &mut player, PlayerInput::default());
    }

    let state = player.state(&world).expect("body");
    assert_eq!(
        state.half_mm,
        [150, 450, 150],
        "the capsule clears the corner, so standing must succeed"
    );
    assert!(!player.crouched());
    assert_eq!(state.motion, PlayerMotion::Idle);
}

#[test]
fn a_stair_ramp_is_walked_by_step_up() {
    use trit_game::add_stair_ramp;

    let mut world = floor_world().0;
    let steps = add_stair_ramp(&mut world, 1, [0, 0, 0], [3_000, 1_200, 0], 2_000, 300);
    assert_eq!(steps, 4);
    world.add_static(1, Aabb::new([3_000, 0, -1_000], [5_000, 1_200, 1_000]));
    let mut player = PlayerController::spawn(&mut world, 1, [-500, 0, 0]);
    for _ in 0..240 {
        tick(&mut world, &mut player, PlayerInput::walk(1_000, 0));
    }
    let body = player.state(&world).expect("body");
    assert!(body.center_mm[0] > 2_800, "x {}", body.center_mm[0]);
    assert!((body.center_mm[1] - body.half_mm[1] - 1_200).abs() <= 2);
    assert!(body.grounded);
}

#[test]
fn running_is_faster_than_walking_and_reports_its_state() {
    let (mut world, mut player) = floor_world();
    for _ in 0..10 {
        tick(&mut world, &mut player, PlayerInput::default());
    }
    let start = player.state(&world).expect("body").center_mm[0];
    for _ in 0..60 {
        tick(
            &mut world,
            &mut player,
            PlayerInput::walk(1_000, 0).with_run(),
        );
    }
    let run_x = player.state(&world).expect("body").center_mm[0] - start;
    assert_eq!(player.motion(), PlayerMotion::Run);
    assert!(
        run_x > 1_400,
        "one second of running should cover more than walking, got {run_x} mm"
    );
}

#[test]
fn held_keys_drive_continuous_walking_and_stop_on_release() {
    let (mut world, mut player) = floor_world();
    let map = PlayerKeyMap::wasd();
    for _ in 0..10 {
        tick(&mut world, &mut player, PlayerInput::default());
    }
    let start = player.state(&world).expect("body").center_mm[2];

    for _ in 0..60 {
        let input = PlayerInput::from_held(&[87], &map);
        tick(&mut world, &mut player, input);
    }
    let moving = player.state(&world).expect("body");
    assert!(
        moving.center_mm[2] > start + 1_000,
        "W should keep walking every step: z = {}",
        moving.center_mm[2]
    );
    assert_eq!(moving.motion, PlayerMotion::Walk);

    for _ in 0..3 {
        let input = PlayerInput::from_held(&[], &map);
        tick(&mut world, &mut player, input);
    }
    let stopped = player.state(&world).expect("body");
    assert_eq!(stopped.velocity_mm_s[2], 0);
    assert_eq!(stopped.motion, PlayerMotion::Idle);
}

#[test]
fn the_runtime_camera_follow_needs_no_after_tick_callback() {
    use trit_kernel::prelude::*;
    use trit_runtime::{CameraFollow, Runtime};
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
    let mut runtime = Runtime::new(frames, WorldPos::new(planet, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_world(world);
    let scene = runtime.scene_ids()[0];
    let body = player.body_id();
    let zone = player.zone();
    let eye = player.eye_height_mm();
    runtime.set_camera_follow(Some(CameraFollow {
        scene,
        zone,
        body,
        eye_mm: eye,
    }));
    let mut backend = HashBackend::default();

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
                |_, _, _| {},
            )
            .expect("frame");
    }

    let world = runtime.world().expect("world");
    let body = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert!(body.center_mm[0] > 1_000);
    assert_eq!(runtime.camera().local_mm.x, body.center_mm[0]);
    assert_eq!(
        runtime.camera().local_mm.y,
        body.center_mm[1] + (eye - body.half_mm[1])
    );
    assert_eq!(runtime.camera_follow().map(|f| f.body), Some(body.id));
}

#[test]
fn logic_only_frames_also_apply_the_camera_follow() {
    use trit_kernel::prelude::*;
    use trit_runtime::{CameraFollow, Runtime};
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
    let (world, player) = floor_world();
    let mut runtime = Runtime::new(frames, WorldPos::new(planet, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_world(world);
    runtime.set_camera_follow(Some(CameraFollow {
        scene: runtime.scene_ids()[0],
        zone: player.zone(),
        body: player.body_id(),
        eye_mm: player.eye_height_mm(),
    }));
    let before = runtime.camera().local_mm;
    let mut backend = HashBackend::default();
    for _ in 0..30 {
        runtime.advance_owned_dt(&mut backend, DT).expect("logic");
    }
    let body = runtime
        .world()
        .and_then(|world| world.zone(player.zone()))
        .and_then(|zone| zone.body(player.body_id()))
        .copied()
        .expect("body");
    assert_ne!(runtime.camera().local_mm, before);
    assert_eq!(runtime.camera().local_mm.x, body.center_mm[0]);
    assert_eq!(
        runtime.camera().local_mm.y,
        body.center_mm[1] + (player.eye_height_mm() - body.half_mm[1])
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

#[test]
fn the_owned_loop_carries_held_keys_into_the_player_hook() {
    use trit_kernel::prelude::*;
    use trit_runtime::FrameInput as InputFrame;
    use trit_runtime::{CameraFollow, Runtime};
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
    let mut runtime = Runtime::new(frames, WorldPos::new(planet, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_world(world);
    let scene = runtime.scene_ids()[0];
    runtime.set_camera_follow(Some(CameraFollow {
        scene,
        zone: player.zone(),
        body: player.body_id(),
        eye_mm: player.eye_height_mm(),
    }));
    let mut backend = HashBackend::default();
    let map = PlayerKeyMap::wasd();
    let start = player
        .state(runtime.world().expect("world"))
        .expect("body")
        .center_mm[2];

    for _ in 0..60 {
        runtime
            .frame_owned_with_input_dt(
                &mut backend,
                InputFrame::held([87]),
                [0.0, 0.0, 0.0, 1.0],
                1,
                DT,
                |scenes, step| {
                    let world = scenes.get_mut(0).expect("scene");
                    let input = PlayerInput::from_held(step.held, &map);
                    assert!(player.step(world, input, step.dt_ns));
                },
                |_, _, _| {},
            )
            .expect("frame");
    }
    let moved = player.state(runtime.world().expect("world")).expect("body");
    assert!(
        moved.center_mm[2] > start + 1_000,
        "held W should walk every frame: z = {}",
        moved.center_mm[2]
    );

    for _ in 0..3 {
        runtime
            .frame_owned_with_input_dt(
                &mut backend,
                InputFrame::held([]),
                [0.0, 0.0, 0.0, 1.0],
                1,
                DT,
                |scenes, step| {
                    let world = scenes.get_mut(0).expect("scene");
                    assert!(player.step(world, PlayerInput::default(), step.dt_ns));
                },
                |_, _, _| {},
            )
            .expect("frame");
    }
    assert_eq!(
        player
            .state(runtime.world().expect("world"))
            .expect("body")
            .velocity_mm_s[2],
        0
    );
}

#[test]
fn a_player_pushes_a_dynamic_box_instead_of_passing_through_it() {
    let (mut world, mut player) = floor_world();
    let boxed = world.spawn(
        1,
        Aabb::new([900, 0, -150], [1_100, 900, 150]),
        [0, 0, 0],
        1,
    );
    for _ in 0..10 {
        tick(&mut world, &mut player, PlayerInput::default());
    }
    for _ in 0..240 {
        tick(&mut world, &mut player, PlayerInput::walk(1_000, 0));
    }

    let state = player.state(&world).expect("player body");
    let body = world
        .zone(1)
        .and_then(|zone| zone.body(boxed))
        .expect("box body");
    assert!(body.center_mm[0] > 1_200, "the box never moved: {body:?}");
    assert!(
        state.center_mm[0] + 150 <= body.center_mm[0] - 100,
        "player {} overlaps box {}",
        state.center_mm[0],
        body.center_mm[0]
    );
}
