//! Several scenes in one loop: logic ticks all, the render path draws one.
//!
//! This is the scene-level version of the logic/render split: `frame_owned_dt`
//! ticks every scene then draws the active one; `advance_owned_dt` ticks every
//! scene and draws nothing. Scenes must not steal each other's tick count.

use trit_kernel::prelude::*;
use trit_runtime::{LevelPack, Runtime, RuntimeError, SceneId};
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
    let ids: Vec<SceneId> = rt.scene_ids().to_vec();
    assert_eq!(rt.active_scene(), Some(ids[0]));
    let mut backend = Counting::default();

    for _ in 0..30 {
        let outcome = rt
            .frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
            .expect("frame")
            .expect("drawn");
        assert_eq!(outcome.steps, 1);
    }

    for id in &ids {
        assert_eq!(
            rt.scene(*id).expect("scene").ticks(),
            30,
            "a scene missed a tick"
        );
    }
    assert_eq!(rt.scenes().ticks(), 30, "a set tick is one game tick");
    assert_eq!(backend.instances.len(), 30);
    assert!(
        backend.instances.iter().all(|count| *count == 1),
        "scene 0 has one body and is the active one"
    );

    assert!(rt.set_active_scene(ids[7]));
    assert_eq!(rt.active_scene(), Some(ids[7]));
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
    let ids: Vec<SceneId> = rt.scene_ids().to_vec();
    let mut backend = Counting::default();

    for _ in 0..120 {
        rt.advance_owned_dt(&mut backend, FRAME_NS).expect("logic");
    }

    for id in &ids {
        assert_eq!(rt.scene(*id).expect("scene").ticks(), 120);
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

    let first = rt.attach_scene(scene(2));
    let second = rt.attach_scene(scene(3));
    assert_eq!(rt.scene_count(), 2);
    assert_eq!(rt.scene_ids(), &[first, second]);
    assert_eq!(
        rt.active_scene(),
        Some(first),
        "attaching does not steal the camera"
    );
    assert_eq!(rt.world().expect("active").body_count(), 2);

    assert!(rt.set_active_scene(second));
    assert_eq!(rt.world().expect("active").body_count(), 3);

    // A removed scene's handle is stale, not reused.
    let third = rt.attach_scene(scene(4));
    assert!(rt.remove_scene(third).is_some());
    assert!(!rt.set_active_scene(third));
    assert_eq!(
        rt.active_scene(),
        Some(second),
        "a rejected switch changes nothing"
    );

    rt.frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
        .expect("frame")
        .expect("drawn");
    assert_eq!(rt.scene(first).expect("scene 0").ticks(), 1);
    assert_eq!(rt.scene(second).expect("scene 1").ticks(), 1);
    assert_eq!(*backend.instances.last().expect("frame"), 3);
}

#[test]
fn removing_a_scene_keeps_the_other_handles_valid() {
    let mut rt = runtime();
    let a = rt.attach_scene(scene(1));
    let b = rt.attach_scene(scene(2));
    let c = rt.attach_scene(scene(3));
    assert_eq!(rt.scene_ids(), &[a, b, c]);
    assert!(rt.set_active_scene(b));

    assert_eq!(rt.remove_scene(b).expect("scene b").body_count(), 2);
    assert_eq!(rt.scene_count(), 2);
    assert_eq!(rt.scene_ids(), &[a, c], "indices shift, handles do not");
    assert!(rt.scene(b).is_none(), "a stale handle stops resolving");
    assert_eq!(
        rt.active_scene(),
        Some(c),
        "the scene that slid into the slot takes over"
    );
    assert_eq!(rt.scene(a).expect("a").body_count(), 1);
    assert_eq!(rt.scene(c).expect("c").body_count(), 3);
    assert!(rt.remove_scene(a).is_some());
    assert!(rt.remove_scene(c).is_some());
    assert_eq!(rt.scene_count(), 0);
    assert!(rt.active_scene().is_none());

    let mut backend = Counting::default();
    assert!(matches!(
        rt.frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {}),
        Err(RuntimeError::NoWorld)
    ));
}

#[test]
fn each_scene_remembers_its_camera_position() {
    let mut rt = runtime();
    let a = rt.attach_scene(scene(1));
    let b = rt.attach_scene(scene(2));
    let mut backend = Counting::default();

    rt.frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |camera, _| {
        camera.local_mm.x += 5_000;
    })
    .expect("frame")
    .expect("drawn");
    let scene_a_camera = rt.camera();
    assert_ne!(scene_a_camera.local_mm.x, 0);

    assert!(rt.set_active_scene(b));
    assert_eq!(
        rt.camera().local_mm.x,
        0,
        "a new scene starts at its own camera, not scene a's"
    );

    rt.frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |camera, _| {
        camera.local_mm.x += 1_000;
    })
    .expect("frame")
    .expect("drawn");

    assert!(rt.set_active_scene(a));
    assert_eq!(
        rt.camera(),
        scene_a_camera,
        "switching back restores scene a's camera"
    );
}

#[test]
fn a_scene_can_come_from_and_go_back_to_a_file() {
    let world = scene(2);
    let text = world.to_scene_text();
    let path = std::env::temp_dir().join(format!("trit-runtime-scene-{}.txt", std::process::id()));
    std::fs::write(&path, &text).expect("write scene");

    let mut rt = runtime();
    let id = rt.attach_scene_file(&path).expect("load scene");
    assert_eq!(rt.scene(id).expect("scene").body_count(), 2);
    assert_eq!(rt.active_scene(), Some(id));

    rt.save_scenes_file(&path).expect("save set");
    let reloaded = WorldSet::load_scenes(&path).expect("reload set");
    std::fs::remove_file(&path).ok();
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded.get(0).expect("scene").to_scene_text(), text);
}

#[test]
fn a_level_pack_can_seed_the_loop() {
    let mut pack = LevelPack::new("demo");
    pack.add_world(scene(1)).expect("scene 0");
    pack.add_world(scene(3)).expect("scene 1");
    let mut rt = runtime().with_level_pack(pack);
    assert_eq!(rt.scene_count(), 2);
    let ids = rt.scene_ids().to_vec();
    assert_eq!(rt.scene(ids[0]).expect("scene 0").body_count(), 1);
    assert_eq!(rt.scene(ids[1]).expect("scene 1").body_count(), 3);

    let mut backend = Counting::default();
    rt.advance_owned_dt(&mut backend, FRAME_NS).expect("logic");
    assert_eq!(rt.scene(ids[0]).expect("scene 0").ticks(), 1);
    assert_eq!(rt.scene(ids[1]).expect("scene 1").ticks(), 1);
    assert_eq!(rt.rendered_frames(), 0, "logic-only draws nothing");
}

/// A backend that records the asset id of every instance.
#[derive(Default)]
struct AssetLog {
    inner: HashBackend,
    frames: Vec<Vec<u64>>,
}

impl ViewBackend for AssetLog {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        self.frames.push(
            frame
                .snapshot
                .instances
                .iter()
                .map(|instance| instance.asset.get())
                .collect(),
        );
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
fn a_body_asset_reaches_the_frame_instead_of_the_frame_default() {
    let mut world = World::new(2_000);
    let body = world.spawn(1, cube([0, 0, 0], 100), [0, 0, 0], 1);
    let mut rt = runtime().with_world(world);
    let scene = rt.scene_ids()[0];
    let mut backend = AssetLog::default();

    rt.frame_owned_dt(&mut backend, CLEAR, 42, FRAME_NS, |_, _| {})
        .expect("frame")
        .expect("drawn");
    assert_eq!(backend.frames[0], vec![42], "asset 0 means frame default");

    assert!(rt
        .scene_mut(scene)
        .expect("scene")
        .set_body_asset(1, body, 7));
    rt.frame_owned_dt(&mut backend, CLEAR, 42, FRAME_NS, |_, _| {})
        .expect("frame")
        .expect("drawn");
    assert_eq!(backend.frames[1], vec![7], "the body's package asset wins");
}
