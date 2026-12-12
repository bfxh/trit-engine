//! Static geometry is part of the picture, not just the collision world.
//!
//! Bodies and statics live in separate id spaces: body ids are world-wide, static
//! ids are per zone. The frame's entity ids must keep them apart while still
//! carrying each static box's real half extents to the renderer.

use trit_kernel::prelude::*;
use trit_runtime::{static_instance_id, Runtime, World};
use trit_spatial::{Aabb, Capsule};
use trit_view_adapter::{shape_hint, FrameOutput, SceneFrame, ShapeView, ViewBackend, ViewError};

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

#[test]
fn statics_from_every_zone_reach_the_frame_with_distinct_ids() {
    let mut world = World::new(2_000);
    let near = world.add_static(0, Aabb::new([-500, -500, -500], [500, 500, 500]));
    let far = world.add_static(1, Aabb::new([2_500, -100, -100], [3_500, 100, 100]));
    assert!(world.set_static_asset(0, near, 7));

    let mut rt = runtime().with_world(world);
    let mut backend = Recording::default();
    rt.frame_owned_dt(&mut backend, [0.0; 4], 42, FRAME_NS, |_, _| {})
        .expect("frame")
        .expect("drawn");

    let frame = backend.last.expect("submitted frame");
    assert_eq!(frame.snapshot.instances.len(), 2);

    let near_view = frame
        .snapshot
        .instances
        .iter()
        .find(|instance| instance.id.get() == static_instance_id(0, near))
        .expect("zone 0 static");
    assert_eq!(
        shape_hint::decode_box(near_view.flags),
        Some([500, 500, 500])
    );
    assert_eq!(near_view.asset.get(), 7, "a static keeps its own asset");
    assert!(
        near_view.prev_transform_m.is_none(),
        "a plain static does not interpolate"
    );

    let far_view = frame
        .snapshot
        .instances
        .iter()
        .find(|instance| instance.id.get() == static_instance_id(1, far))
        .expect("zone 1 static");
    assert_eq!(
        shape_hint::decode_box(far_view.flags),
        Some([500, 100, 100]),
        "the static's real half extents reach the view"
    );
    assert_ne!(near_view.id, far_view.id, "zone ids keep statics distinct");
}

#[test]
fn a_moving_platform_keeps_the_previous_box_for_interpolation() {
    let mut world = World::new(2_000);
    let platform = world.add_platform(
        0,
        Aabb::new([-500, 0, -500], [500, 200, 500]),
        [1_000, 0, 0],
        1,
        u16::MAX,
    );

    let mut rt = runtime().with_world(world);
    let mut backend = Recording::default();
    rt.frame_owned_dt(&mut backend, [0.0; 4], 42, FRAME_NS, |_, _| {})
        .expect("first frame")
        .expect("drawn");
    let id = static_instance_id(0, platform);
    let first = backend
        .last
        .as_ref()
        .expect("first frame")
        .snapshot
        .instances
        .iter()
        .find(|instance| instance.id.get() == id)
        .expect("platform instance");
    assert!(
        first.prev_transform_m.is_none(),
        "the first frame has no earlier box"
    );

    rt.frame_owned_dt(&mut backend, [0.0; 4], 42, FRAME_NS, |_, _| {})
        .expect("second frame")
        .expect("drawn");
    let second = backend
        .last
        .as_ref()
        .expect("second frame")
        .snapshot
        .instances
        .iter()
        .find(|instance| instance.id.get() == id)
        .expect("platform instance");
    let previous = second
        .prev_transform_m
        .expect("the platform has a previous box after one tick");
    let now = second.transform_m;
    let moved = ((now[0] - previous[0]).powi(2)
        + (now[1] - previous[1]).powi(2)
        + (now[2] - previous[2]).powi(2))
    .sqrt();
    assert!(moved > 0.001, "the platform moved between the two boxes");
}

#[test]
fn a_capsule_platform_reaches_the_frame_with_its_shape_and_previous_pose() {
    let mut world = World::new(2_000);
    let platform = world.add_capsule_platform(
        0,
        [0, 500, 0],
        Capsule::new(300, 100),
        [0, 1_000, 0],
        1,
        u16::MAX,
    );

    let mut rt = runtime().with_world(world);
    let mut backend = Recording::default();
    rt.frame_owned_dt(&mut backend, [0.0; 4], 42, FRAME_NS, |_, _| {})
        .expect("first frame")
        .expect("drawn");
    let id = static_instance_id(0, platform);
    let first = backend
        .last
        .as_ref()
        .expect("first frame")
        .snapshot
        .instances
        .iter()
        .find(|instance| instance.id.get() == id)
        .expect("capsule platform instance");
    match first.shape {
        Some(ShapeView::Capsule {
            radius_m,
            half_height_m,
        }) => {
            assert!((radius_m - 0.3).abs() < 1e-6, "radius {radius_m}");
            assert!((half_height_m - 0.1).abs() < 1e-6, "half {half_height_m}");
        }
        other => panic!("capsule platform is not a capsule in the frame: {other:?}"),
    }
    assert!(
        first.prev_transform_m.is_none(),
        "the first frame has no earlier capsule"
    );

    rt.frame_owned_dt(&mut backend, [0.0; 4], 42, FRAME_NS, |_, _| {})
        .expect("second frame")
        .expect("drawn");
    let second = backend
        .last
        .as_ref()
        .expect("second frame")
        .snapshot
        .instances
        .iter()
        .find(|instance| instance.id.get() == id)
        .expect("capsule platform instance");
    let previous = second
        .prev_transform_m
        .expect("the capsule platform has a previous envelope after one tick");
    let moved = ((second.transform_m[1] - previous[1]).powi(2)).sqrt();
    assert!(
        moved > 0.001,
        "the capsule platform moved between the two frames"
    );
}
