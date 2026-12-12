//! Draws a body capsule beside a static capsule through the real view contract.
//!
//! ```text
//! cargo run --release -p trit-swrast --example static_capsule_demo
//! ```
//!
//! Both instances carry `ShapeSpec::Capsule`; the static one is the shape that
//! M1.113 lifted from a box-only `StaticBody` into the same contract. The floor
//! stays a box so the rounded sides have a straight reference.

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
        InstanceSpec {
            id: 1,
            asset: 7,
            position: WorldPos::new(world, Vec3Mm::new(-1_200, 0, 8_000)),
            prev_position: None,
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: Some(ShapeSpec::Capsule {
                radius_mm: 400,
                half_height_mm: 1_200,
            }),
            flags: shape_hint::with_capsule(0, 400, 1_200),
        },
        InstanceSpec {
            id: 2,
            asset: 8,
            position: WorldPos::new(world, Vec3Mm::new(1_200, 0, 8_000)),
            prev_position: None,
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: Some(ShapeSpec::Capsule {
                radius_mm: 500,
                half_height_mm: 1_000,
            }),
            flags: shape_hint::with_capsule(0, 500, 1_000),
        },
        InstanceSpec {
            id: 3,
            asset: 9,
            position: WorldPos::new(world, Vec3Mm::new(0, -1_900, 8_000)),
            prev_position: None,
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: Some(ShapeSpec::Box {
                half_mm: [3_600, 200, 1_600],
            }),
            flags: shape_hint::with_box(0, [3_600, 200, 1_600]),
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
    let mut file = BufWriter::new(File::create("static_capsule.ppm").expect("create"));
    backend.write_ppm(&mut file).expect("write");

    println!(
        "static_capsule {}x{}: {} triangles, {} covered px, hash {:016x}",
        W, H, stats.triangles, stats.covered_px, output.pixels_hash
    );
}
