//! A player box in the real loop: fall, walk into a wall, jump, and keep
//! running with rendering off.
//!
//! ```text
//! cargo run --release -p trit-game --example player_demo
//! ```

use trit_game::{PlayerController, PlayerInput};
use trit_kernel::prelude::*;
use trit_runtime::Runtime;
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

fn scene() -> (World, PlayerController) {
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([-20_000, -500, -20_000], [20_000, 0, 20_000]));
    world.add_static(1, Aabb::new([3_000, 0, -1_000], [3_200, 900, 1_000]));
    let player = PlayerController::spawn(&mut world, 1, [0, 1_000, 0]);
    (world, player)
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
    let eye = player.eye_height_mm();
    let half_y = player.half_mm()[1];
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
            |camera, scenes, _| {
                let body = scenes
                    .get(0)
                    .and_then(|world| world.zone(1))
                    .and_then(|zone| zone.body(body))
                    .copied()
                    .expect("body");
                peak = peak.max(body.center_mm[1]);
                *camera = WorldPos::new(
                    camera.frame,
                    Vec3Mm::new(
                        body.center_mm[0],
                        body.center_mm[1] + (eye - half_y),
                        body.center_mm[2],
                    ),
                );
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

    // 3. Jump from the floor.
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

    // 2. Walk into the wall.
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
    println!(
        "runtime: {} ticks, {} rendered frames, {} skipped frames",
        rt.tick_count(),
        rt.rendered_frames(),
        rt.skipped_frames()
    );
}
