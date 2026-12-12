//! Draws one capsule through the real view contract and writes a PPM.
//!
//! ```text
//! cargo run --release -p trit-swrast --example capsule_demo
//! ```
//!
//! The frame carries only the shape hint in `InstanceView::flags`; this backend
//! decodes it into a tessellated capsule. The same frame submitted to a backend
//! that ignores the hint still draws the envelope cube from the asset id.

use std::fs::File;
use std::io::BufWriter;

use trit_kernel::prelude::*;
use trit_swrast::Swrast;
use trit_view_adapter::{shape_hint, CameraPose, InstanceSpec, ViewAdapter, ViewBackend};

const W: u32 = 480;
const H: u32 = 270;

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

    let capsule = InstanceSpec {
        id: 1,
        asset: 7,
        position: WorldPos::new(world, Vec3Mm::new(0, 0, 8_000)),
        prev_position: None,
        rotation_q30: None,
        prev_rotation_q30: None,
        shape: None,
        flags: shape_hint::with_capsule(0, 400, 1_200),
    };
    let snapshot = adapter
        .build_snapshot(Tick(0), camera, CameraPose::new(0.0, 0.0), &[capsule])
        .expect("snapshot");
    let frame = adapter
        .build_frame(snapshot, 0.0, [0.72, 0.80, 0.90, 1.0], Vec::new())
        .expect("frame");

    let mut backend = Swrast::new(W, H);
    backend.set_world_anchor([0.0, 0.0, 0.0]);
    let output = backend.submit(&frame).expect("submit");
    let stats = backend.stats();
    let mut file = BufWriter::new(File::create("capsule.ppm").expect("create"));
    backend.write_ppm(&mut file).expect("write");

    println!(
        "capsule {}x{}: {} triangles, {} covered px, hash {:016x}",
        W, H, stats.triangles, stats.covered_px, output.pixels_hash
    );
}
