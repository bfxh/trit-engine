//! Draws a capsule platform carrying a capsule rider.
//!
//! ```text
//! cargo run --release -p trit-swrast --example capsule_platform_demo
//! ```
//!
//! The platform is a static body with `ShapeSpec::Capsule` and a velocity; the
//! rider is a body capsule resting on its top. M1.114 is what lets both the
//! platform and its passenger keep the rounded shape instead of falling back to
//! the envelope box.

use std::fs::File;
use std::io::BufWriter;

use trit_kernel::prelude::*;
use trit_swrast::Swrast;
use trit_view_adapter::{
    shape_hint, CameraPose, InstanceSpec, ShapeSpec, ViewAdapter, ViewBackend,
};

const W: u32 = 640;
const H: u32 = 360;

fn main() {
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
    let mut adapter = ViewAdapter::new(frames);
    let camera = WorldPos::new(world, Vec3Mm::ZERO);

    let instances = vec![
        // Static capsule platform: radius 400, cylinder half-height 400, so its
        // envelope top is y = 800.
        InstanceSpec {
            id: 1,
            asset: 7,
            position: WorldPos::new(world, Vec3Mm::new(0, 0, 6_000)),
            prev_position: None,
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: Some(ShapeSpec::Capsule {
                radius_mm: 400,
                half_height_mm: 400,
            }),
            flags: shape_hint::with_capsule(0, 400, 400),
        },
        // Body capsule rider: radius 200, half-height 400, bottom at y = 800.
        InstanceSpec {
            id: 2,
            asset: 8,
            position: WorldPos::new(world, Vec3Mm::new(0, 1_400, 6_000)),
            prev_position: None,
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: Some(ShapeSpec::Capsule {
                radius_mm: 200,
                half_height_mm: 400,
            }),
            flags: shape_hint::with_capsule(0, 200, 400),
        },
        // The floor stays a box and touches the platform's bottom at y = -800.
        InstanceSpec {
            id: 3,
            asset: 9,
            position: WorldPos::new(world, Vec3Mm::new(0, -1_100, 6_000)),
            prev_position: None,
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: Some(ShapeSpec::Box {
                half_mm: [2_500, 300, 1_200],
            }),
            flags: shape_hint::with_box(0, [2_500, 300, 1_200]),
        },
    ];
    let snapshot = adapter
        .build_snapshot(Tick(0), camera, CameraPose::new(0.0, 0.0), &instances)
        .expect("snapshot");
    let frame = adapter
        .build_frame(snapshot, 0.0, [0.72, 0.80, 0.90, 1.0], Vec::new())
        .expect("frame");

    let mut backend = Swrast::new(W, H);
    backend.set_world_anchor([0.0, 0.0, 0.0]);
    let output = backend.submit(&frame).expect("submit");
    let stats = backend.stats();
    let mut file = BufWriter::new(File::create("capsule_platform.ppm").expect("create"));
    backend.write_ppm(&mut file).expect("write");

    println!(
        "capsule_platform {}x{}: {} triangles, {} covered px, hash {:016x}",
        W, H, stats.triangles, stats.covered_px, output.pixels_hash
    );
}
