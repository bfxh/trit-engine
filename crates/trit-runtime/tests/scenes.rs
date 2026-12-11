//! Several scenes in one loop: logic ticks all, the render path draws one.
//!
//! This is the scene-level version of the logic/render split: `frame_owned_dt`
//! ticks every scene then draws the active one; `advance_owned_dt` ticks every
//! scene and draws nothing. Scenes must not steal each other's tick count.

use trit_kernel::prelude::*;
use trit_runtime::{Runtime, RuntimeError};
use trit_spatial::Aabb;
use trit_view_adapter::{
    FrameOutput, HashBackend, InputEvent, PointerSample, SceneFrame, ViewBackend, ViewError,
};
use trit_world::{World, WorldSet};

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

fn scene(bodies: usize) -> World {
    let mut world = World::new(2_000);
    for i in 0..bodies {
        world.spawn(1, cube([i as i64 * 400, 0, 0], 100), [100, 0, 0], 1);
    }
    world
}

/// A backend that remembers how many instances each frame was drawn with.
#[derive(Default)]
struct Counting {
    inner: HashBackend,
    instances: Vec<usize>,
}

impl ViewBackend for Counting {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        self.instances.push(frame.snapshot.instances.len());
        self.inner.submit(frame)
    }

    fn drain_input(&mut self) -> Vec<InputEvent> {
        self.inner.drain_input()
    }

    fn latest_pointer(&self) -> Option<PointerSample> {
        self.inner.latest_pointer()
    }
}

#[test]
fn every_scene_ticks_once_per_step_and_only_the_active_one_is_drawn() {
    let mut set = WorldSet::new();
    for i in 0..8 {
        let index = set.add_scene(2_000);
        let world = set.get_mut(index).expect("scene");
        for body in 0..=i {
            world.spawn(1, cube([body as i64 * 400, 0, 0], 100), [100, 0, 0], 1);
        }
    }
    let mut rt = runtime().with_scenes(set);
    assert_eq!(rt.scene_count(), 8);
    let mut backend = Counting::default();

    for _ in 0..30 {
        let outcome = rt
            .frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
            .expect("frame")
            .expect("drawn");
        assert_eq!(outcome.steps, 1);
    }

    for scene in 0..8 {
        assert_eq!(
            rt.scene(scene).expect("scene").ticks(),
            30,
            "scene {scene} missed a tick"
        );
    }
    assert_eq!(rt.scenes().ticks(), 30, "a set tick is one game tick");
    assert_eq!(backend.instances.len(), 30);
    assert!(
        backend.instances.iter().all(|count| *count == 1),
        "scene 0 has one body and is the active one"
    );

    assert!(rt.set_active_scene(7));
    rt.frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
        .expect("frame")
        .expect("drawn");
    assert_eq!(
        *backend.instances.last().expect("one more frame"),
        8,
        "scene 7's eight bodies are now the ones drawn"
    );
}

#[test]
fn a_logic_only_frame_ticks_every_scene_and_submits_nothing() {
    let mut set = WorldSet::new();
    for _ in 0..8 {
        let index = set.add_scene(2_000);
        set.get_mut(index)
            .expect("scene")
            .spawn(1, cube([0, 0, 0], 100), [100, 0, 0], 1);
    }
    let mut rt = runtime().with_scenes(set);
    let mut backend = Counting::default();

    for _ in 0..120 {
        rt.advance_owned_dt(&mut backend, FRAME_NS).expect("logic");
    }

    for scene in 0..8 {
        assert_eq!(rt.scene(scene).expect("scene").ticks(), 120);
    }
    assert_eq!(rt.rendered_frames(), 0);
    assert_eq!(rt.skipped_frames(), 120);
    assert_eq!(
        backend.instances.len(),
        0,
        "no submission while rendering off"
    );
}

#[test]
fn scenes_can_be_attached_one_at_a_time_and_active_follows() {
    let mut rt = runtime();
    let mut backend = Counting::default();
    assert!(matches!(
        rt.frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {}),
        Err(RuntimeError::NoWorld)
    ));

    assert_eq!(rt.attach_scene(scene(2)), 0);
    assert_eq!(rt.attach_scene(scene(3)), 1);
    assert_eq!(rt.scene_count(), 2);
    assert_eq!(rt.active_scene(), 0, "attaching does not steal the camera");
    assert_eq!(rt.world().expect("active").body_count(), 2);

    assert!(rt.set_active_scene(1));
    assert_eq!(rt.world().expect("active").body_count(), 3);
    assert!(!rt.set_active_scene(9));
    assert_eq!(rt.active_scene(), 1, "a rejected switch changes nothing");

    rt.frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
        .expect("frame")
        .expect("drawn");
    assert_eq!(rt.scene(0).expect("scene 0").ticks(), 1);
    assert_eq!(rt.scene(1).expect("scene 1").ticks(), 1);
    assert_eq!(*backend.instances.last().expect("frame"), 3);
}
