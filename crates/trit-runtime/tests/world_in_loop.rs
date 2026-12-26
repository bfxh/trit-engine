//! The loop, not the caller, owns the world.
//!
//! Three claims: the owned world ticks once per fixed step and not on paused
//! frames; a headless loop ticks it with nothing drawn; and asking for an owned
//! frame without a world is an error instead of an empty scene.

use trit_kernel::prelude::*;
use trit_runtime::{GameState, Runtime, RuntimeError, World};
use trit_spatial::Aabb;
use trit_view_adapter::{
    FrameOutput, HashBackend, InputEvent, PointerSample, SceneFrame, ViewBackend, ViewError,
};

const ZONES: u64 = 8;
const PER_ZONE: u64 = 8;
const FRAME_NS: u64 = 1_000_000_000 / 120;
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn runtime() -> Runtime {
    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let world = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");
    Runtime::new(frames, WorldPos::new(world, Vec3Mm::ZERO), 0.022, 89.0).with_fixed_step_hz(120.0)
}

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// 8 zones of 8 bodies, each body heading for a wall at x = 4 000 mm.
fn world() -> World {
    let mut world = World::new(2_000);
    for zone in 0..ZONES {
        world.add_static(zone, cube([4_500, 0, 0], 100));
        for body in 0..PER_ZONE {
            let x = body as i64 * 400;
            world.spawn(zone, cube([x, 0, 0], 100), [100, 0, 0], 1);
        }
    }
    world
}

#[test]
fn the_loop_ticks_the_world_once_per_step() {
    let mut rt = runtime().with_world(world());
    let mut backend = HashBackend::default();

    for _ in 0..120 {
        let outcome = rt
            .frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
            .expect("frame")
            .expect("drawn");
        assert_eq!(outcome.steps, 1);
    }

    let world = rt.world().expect("world");
    assert_eq!(world.ticks(), 120, "one tick per fixed step");
    assert_eq!(rt.tick_count(), 120);
    assert_eq!(world.body_count(), (ZONES * PER_ZONE) as usize);
    assert_eq!(world.grid_rebuilds(), ZONES, "each zone grid builds once");
    // Every body moves one millimetre per tick; after the first build all
    // subsequent moves are patched in place instead of rebuilding.
    assert_eq!(
        world.grid_updates(),
        (120 - 1) * ZONES * PER_ZONE,
        "all sixty-four bodies patched per tick"
    );
    let moved = world
        .zone(0)
        .unwrap()
        .bodies()
        .iter()
        .filter(|body| body.center_mm[0] != body.prev_center_mm[0])
        .count();
    assert_eq!(moved, PER_ZONE as usize, "all eight bodies moved");
}

#[test]
fn a_headless_loop_ticks_the_world_and_draws_nothing() {
    let mut rt = runtime().with_world(world());
    let mut backend = HashBackend::default();

    for _ in 0..120 {
        rt.advance_owned_dt(&mut backend, FRAME_NS).expect("frame");
    }
    let world = rt.world().expect("world");
    assert_eq!(world.ticks(), 120);
    assert_eq!(rt.tick_count(), 120);
    assert_eq!(rt.skipped_frames(), 120);
    assert_eq!(backend.submits(), 0, "nothing was submitted");
}

#[test]
fn a_paused_loop_leaves_the_world_alone() {
    let mut rt = runtime().with_world(world());
    let mut backend = HashBackend::default();
    rt.set_state(GameState::Paused).unwrap();

    let before = rt.world().unwrap().ticks();
    assert!(rt
        .frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
        .expect("paused frames are legal")
        .is_none());
    assert_eq!(rt.world().unwrap().ticks(), before);
    assert_eq!(rt.tick_count(), 0);
}

#[test]
fn an_owned_frame_without_a_world_is_an_error() {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    let err = rt
        .frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
        .unwrap_err();
    assert!(matches!(err, RuntimeError::NoWorld), "{err}");
}

/// A backend that keeps the last snapshot's instance list so the test can check
/// what the loop actually put in the frame.
#[derive(Default)]
struct Capture {
    submits: u64,
    instances: Vec<(u64, u64)>,
}

impl ViewBackend for Capture {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        frame.validate()?;
        self.submits += 1;
        self.instances = frame
            .snapshot
            .instances
            .iter()
            .map(|instance| (instance.id.get(), instance.asset.get()))
            .collect();
        Ok(FrameOutput {
            frame_id: frame.frame_id,
            width: 1,
            height: 1,
            pixels_hash: 0,
            hits: Vec::new(),
        })
    }

    fn drain_input(&mut self) -> Vec<InputEvent> {
        Vec::new()
    }

    fn latest_pointer(&self) -> Option<PointerSample> {
        None
    }
}

#[test]
fn bodies_are_drawn_with_the_asset_the_loop_was_given() {
    let mut rt = runtime().with_world(world());
    let mut backend = Capture::default();
    rt.frame_owned_dt(&mut backend, CLEAR, 42, FRAME_NS, |_, _| {})
        .expect("frame")
        .expect("drawn");

    assert_eq!(backend.submits, 1);
    assert_eq!(
        backend.instances.len(),
        (ZONES * PER_ZONE + ZONES) as usize,
        "64 bodies plus one static wall per zone"
    );
    assert!(backend.instances.iter().all(|(_, asset)| *asset == 42));
    let ids: std::collections::HashSet<u64> = backend.instances.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids.len(),
        (ZONES * PER_ZONE + ZONES) as usize,
        "body and static ids must both be unique"
    );
}
