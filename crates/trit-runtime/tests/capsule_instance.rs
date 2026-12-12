//! A capsule must reach the view contract as a shape hint, not disappear into
//! its AABB envelope.

use trit_kernel::prelude::*;
use trit_runtime::{Runtime, World};
use trit_spatial::{Aabb, Capsule};
use trit_view_adapter::{shape_hint, FrameOutput, SceneFrame, ViewBackend, ViewError};

const FRAME_NS: u64 = 1_000_000_000 / 120;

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

#[derive(Default)]
struct Recording {
    last: Option<SceneFrame>,
}

impl ViewBackend for Recording {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        self.last = Some(frame.clone());
        Ok(FrameOutput {
            frame_id: frame.frame_id,
            width: 1,
            height: 1,
            pixels_hash: 0,
            hits: Vec::new(),
        })
    }
}

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn a_capsule_body_carries_its_shape_into_the_frame() {
    let mut world = World::new(2_000);
    world.add_static(0, Aabb::new([-5_000, -500, -5_000], [5_000, 0, 5_000]));
    let capsule = world.spawn_capsule_filtered(
        0,
        [0, 451, 0],
        Capsule::new(150, 300),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    let boxed = world.spawn(0, cube([1_000, 100, 0], 100), [0, 0, 0], 1);

    let mut rt = runtime().with_world(world);
    let mut backend = Recording::default();
    rt.frame_owned_dt(&mut backend, [0.0; 4], 1, FRAME_NS, |_, _| {})
        .expect("frame")
        .expect("drawn");

    let frame = backend.last.expect("submitted frame");
    let capsule_view = frame
        .snapshot
        .instances
        .iter()
        .find(|instance| instance.id.get() == capsule)
        .expect("capsule instance");
    assert_eq!(
        shape_hint::decode_capsule(capsule_view.flags),
        Some((150, 300))
    );
    assert_eq!(
        shape_hint::decode_box(capsule_view.flags),
        None,
        "a capsule must not also read as a box"
    );
    let box_view = frame
        .snapshot
        .instances
        .iter()
        .find(|instance| instance.id.get() == boxed)
        .expect("box instance");
    assert_eq!(shape_hint::decode_capsule(box_view.flags), None);
    assert_eq!(
        shape_hint::decode_box(box_view.flags),
        Some([100, 100, 100]),
        "the box's real half extents reach the view"
    );
}
