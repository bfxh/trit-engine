//! Draws three spheres with different orientations on a box floor.
//!
//! ```text
//! cargo run --release -p trit-swrast --example sphere_roll_demo
//! ```
//!
//! A sphere's silhouette is the same at every angle, so the tinted bands are
//! what make M1.122's orientation visible. The middle sphere is at identity;
//! the side spheres are rolled about z in opposite directions.

use std::f32::consts::FRAC_PI_8;
use std::fs::File;
use std::io::BufWriter;

use trit_kernel::prelude::*;
use trit_swrast::Swrast;
use trit_view_adapter::{
    shape_hint, CameraPose, InstanceSpec, ShapeSpec, ViewAdapter, ViewBackend,
};

const W: u32 = 640;
const H: u32 = 360;
const QUAT_ONE: f32 = 1_073_741_824.0;

fn orientation_z(angle: f32) -> [i32; 4] {
    [
        0,
        0,
        (angle.sin() * QUAT_ONE).round() as i32,
        (angle.cos() * QUAT_ONE).round() as i32,
    ]
}

fn sphere(frame: FrameId, id: u64, asset: u64, x: i64, angle: f32) -> InstanceSpec {
    let rotation = orientation_z(angle);
    InstanceSpec {
        id,
        asset,
        position: WorldPos::new(frame, Vec3Mm::new(x, 500, 6_000)),
        prev_position: None,
        rotation_q30: Some(rotation),
        prev_rotation_q30: Some(rotation),
        shape: Some(ShapeSpec::Capsule {
            radius_mm: 500,
            half_height_mm: 0,
        }),
        flags: shape_hint::with_capsule(0, 500, 0),
    }
}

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
        sphere(world, 1, 7, -1_200, FRAC_PI_8),
        sphere(world, 2, 8, 0, 0.0),
        sphere(world, 3, 9, 1_200, -FRAC_PI_8),
        InstanceSpec {
            id: 4,
            asset: 10,
            position: WorldPos::new(world, Vec3Mm::new(0, -300, 6_000)),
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
    let mut file = BufWriter::new(File::create("sphere_roll.ppm").expect("create"));
    backend.write_ppm(&mut file).expect("write");

    println!(
        "sphere_roll {}x{}: {} triangles, {} covered px, hash {:016x}",
        W, H, stats.triangles, stats.covered_px, output.pixels_hash
    );
}
