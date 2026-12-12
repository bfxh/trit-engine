//! A player box in the real loop: fall, walk into a wall, jump, step up, crouch,
//! hold a key, and keep running with rendering off.
//!
//! ```text
//! cargo run --release -p trit-game --example player_demo
//! ```

use trit_game::{add_stair_ramp, PlayerController, PlayerInput, PlayerKeyMap};
use trit_kernel::prelude::*;
use trit_runtime::{CameraFollow, FrameInput as InputFrame, Runtime};
use trit_spatial::Aabb;
use trit_view_adapter::HashBackend;
use trit_world::World;

const FRAME_NS: u64 = 1_000_000_000 / 120;
const CLEAR: [f32; 4] = [0.02, 0.02, 0.03, 1.0];

fn runtime() -> Runtime {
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
    Runtime::new(frames, WorldPos::new(planet, Vec3Mm::ZERO), 0.022, 89.0).with_fixed_step_hz(120.0)
}

fn floor() -> World {
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([-20_000, -500, -20_000], [20_000, 0, 20_000]));
    world
}

fn scene() -> (World, PlayerController) {
    let mut world = floor();
    world.add_static(1, Aabb::new([3_000, 0, -1_000], [3_200, 900, 1_000]));
    let player = PlayerController::spawn(&mut world, 1, [0, 1_000, 0]);
    (world, player)
}

fn step_scene() -> (World, PlayerController) {
    let mut world = floor();
    world.add_static(1, Aabb::new([1_000, 0, -2_000], [4_000, 300, 2_000]));
    let player = PlayerController::spawn(&mut world, 1, [0, 0, 0]);
    (world, player)
}

fn crouch_scene() -> (World, PlayerController) {
    let mut world = floor();
    // 650 mm clearance: standing (900) cannot pass, crouching (500) can.
    world.add_static(1, Aabb::new([800, 650, -2_000], [3_000, 800, 2_000]));
    let player = PlayerController::spawn(&mut world, 1, [0, 0, 0]);
    (world, player)
}

fn follow(rt: &mut Runtime, player: &PlayerController) {
    let scene = rt.scene_ids()[0];
    rt.set_camera_follow(Some(CameraFollow {
        scene,
        zone: player.zone(),
        body: player.body_id(),
        eye_mm: player.eye_height_mm(),
    }));
}

/// Run `frames` frames with a fixed intent and return the highest centre seen.
fn run(
    rt: &mut Runtime,
    backend: &mut HashBackend,
    player: &mut PlayerController,
    input: PlayerInput,
    frames: u32,
) -> i64 {
    let body = player.body_id();
    let mut peak = i64::MIN;
    for _ in 0..frames {
        rt.frame_owned_dt_with(
            backend,
            CLEAR,
            1,
            FRAME_NS,
            |scenes, step| {
                let world = scenes.get_mut(0).expect("scene");
                assert!(player.step(world, input, step.dt_ns));
            },
            |_, scenes, _| {
                let body = scenes
                    .get(0)
                    .and_then(|world| world.zone(1))
                    .and_then(|zone| zone.body(body))
                    .copied()
                    .expect("body");
                peak = peak.max(body.center_mm[1]);
            },
        )
        .expect("frame");
    }
    peak
}

fn main() {
    let (world, mut player) = scene();
    let wall_face = 3_000;
    let mut rt = runtime().with_world(world);
    follow(&mut rt, &player);
    let mut backend = HashBackend::default();

    // 1. Fall from 1 m above the floor.
    run(
        &mut rt,
        &mut backend,
        &mut player,
        PlayerInput::default(),
        90,
    );
    let landed = player.state(rt.world().expect("world")).expect("body");
    println!(
        "fall: 90 frames, centre y {}, grounded {}, submits {}",
        landed.center_mm[1],
        landed.grounded,
        backend.submits()
    );

    // 2. Jump from the floor.
    let floor_y = landed.center_mm[1];
    run(&mut rt, &mut backend, &mut player, PlayerInput::jump(), 1);
    let peak = run(
        &mut rt,
        &mut backend,
        &mut player,
        PlayerInput::default(),
        120,
    );
    let after_jump = player.state(rt.world().expect("world")).expect("body");
    println!(
        "jump: peak centre y {} (+{} mm), landed y {}, grounded {}",
        peak,
        peak - floor_y,
        after_jump.center_mm[1],
        after_jump.grounded
    );

    // 3. Walk into the wall.
    run(
        &mut rt,
        &mut backend,
        &mut player,
        PlayerInput::walk(1_000, 0),
        180,
    );
    let stopped = player.state(rt.world().expect("world")).expect("body");
    println!(
        "walk: centre x {}, front x {} (wall face {}), grounded {}",
        stopped.center_mm[0],
        stopped.center_mm[0] + player.half_mm()[0],
        wall_face,
        stopped.grounded
    );

    // 4. Rendering off: the player and the camera keep running, nothing submits.
    let submits_before = backend.submits();
    rt.set_render_enabled(false);
    let start_x = stopped.center_mm[0];
    run(
        &mut rt,
        &mut backend,
        &mut player,
        PlayerInput::walk(-1_000, 0),
        120,
    );
    let walked = player.state(rt.world().expect("world")).expect("body");
    println!(
        "render off: x {} -> {} ({} mm), submits {} -> {}, camera x {}",
        start_x,
        walked.center_mm[0],
        walked.center_mm[0] - start_x,
        submits_before,
        backend.submits(),
        rt.camera().local_mm.x
    );

    // 5. Step up a 300 mm lip without a jump.
    let (world, mut stepper) = step_scene();
    let mut step_rt = runtime().with_world(world);
    follow(&mut step_rt, &stepper);
    let mut step_backend = HashBackend::default();
    run(
        &mut step_rt,
        &mut step_backend,
        &mut stepper,
        PlayerInput::walk(1_000, 0),
        120,
    );
    let on_step = stepper
        .state(step_rt.world().expect("world"))
        .expect("body");
    println!(
        "step: centre y {}, feet y {}, motion {:?}, x {}",
        on_step.center_mm[1],
        on_step.center_mm[1] - on_step.half_mm[1],
        on_step.motion,
        on_step.center_mm[0]
    );

    // 6. Walk up a 1.2 m stair ramp (four 300 mm steps).
    let mut ramp_world = floor();
    let steps = add_stair_ramp(&mut ramp_world, 1, [0, 0, 0], [3_000, 1_200, 0], 2_000, 300);
    ramp_world.add_static(1, Aabb::new([3_000, 0, -1_000], [5_000, 1_200, 1_000]));
    let mut ramper = PlayerController::spawn(&mut ramp_world, 1, [-500, 0, 0]);
    let mut ramp_rt = runtime().with_world(ramp_world);
    follow(&mut ramp_rt, &ramper);
    let mut ramp_backend = HashBackend::default();
    run(
        &mut ramp_rt,
        &mut ramp_backend,
        &mut ramper,
        PlayerInput::walk(1_000, 0),
        240,
    );
    let on_ramp = ramper.state(ramp_rt.world().expect("world")).expect("body");
    println!(
        "ramp: {} steps, centre x {}, feet y {}, grounded {}",
        steps,
        on_ramp.center_mm[0],
        on_ramp.center_mm[1] - on_ramp.half_mm[1],
        on_ramp.grounded
    );

    // 7. Crouch under a 650 mm ceiling; standing is refused until clear.
    let (world, mut croucher) = crouch_scene();
    let mut crouch_rt = runtime().with_world(world);
    follow(&mut crouch_rt, &croucher);
    let mut crouch_backend = HashBackend::default();
    run(
        &mut crouch_rt,
        &mut crouch_backend,
        &mut croucher,
        PlayerInput::walk(1_000, 0).with_crouch(),
        90,
    );
    let crouched = croucher
        .state(crouch_rt.world().expect("world"))
        .expect("body");
    println!(
        "crouch: half y {}, motion {:?}, x {}",
        crouched.half_mm[1], crouched.motion, crouched.center_mm[0]
    );
    run(
        &mut crouch_rt,
        &mut crouch_backend,
        &mut croucher,
        PlayerInput::default(),
        5,
    );
    let blocked = croucher
        .state(crouch_rt.world().expect("world"))
        .expect("body");
    println!(
        "crouch release under ceiling: half y {} (still crouched: {})",
        blocked.half_mm[1],
        croucher.crouched()
    );

    // 9. Held-key input reaches the player hook as state, not one event.
    let mut held_world = floor();
    let mut held_player = PlayerController::spawn(&mut held_world, 1, [0, 0, 0]);
    let mut held_rt = runtime().with_world(held_world);
    follow(&mut held_rt, &held_player);
    let mut held_backend = HashBackend::default();
    let map = PlayerKeyMap::wasd();
    let start = held_player
        .state(held_rt.world().expect("world"))
        .expect("body")
        .center_mm[2];
    for _ in 0..60 {
        held_rt
            .frame_owned_with_input_dt(
                &mut held_backend,
                InputFrame::held([map.forward]),
                CLEAR,
                1,
                FRAME_NS,
                |scenes, step| {
                    let world = scenes.get_mut(0).expect("scene");
                    let input = PlayerInput::from_held(step.held, &map);
                    assert!(held_player.step(world, input, step.dt_ns));
                },
                |_, _, _| {},
            )
            .expect("frame");
    }
    let held = held_player
        .state(held_rt.world().expect("world"))
        .expect("body");
    println!(
        "held W: z {} -> {} ({} mm), held keys {:?}",
        start,
        held.center_mm[2],
        held.center_mm[2] - start,
        held_rt.held_keys()
    );
    println!(
        "runtime: {} ticks, {} rendered frames, {} skipped frames",
        rt.tick_count(),
        rt.rendered_frames(),
        rt.skipped_frames()
    );
}
