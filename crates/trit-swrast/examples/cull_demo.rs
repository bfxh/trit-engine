//! What the frustum test buys: the same scene submitted twice per frame, once
//! with culling and once without, pixels compared every frame.
//!
//! ```text
//! cargo run --release -p trit-swrast --example cull_demo
//! TRIT_CULL_INSTANCES=8000 cargo run --release -p trit-swrast --example cull_demo
//! ```
//!
//! The camera spins 3° per frame through a field of boxes, so at any instant most
//! of them are behind it, beside it, or past the far plane. If a single pixel
//! differs the demo fails: a cull that changes the image is a bug, not an
//! optimization.

use std::time::Instant;

use trit_kernel::prelude::*;
use trit_swrast::Swrast;
use trit_view_adapter::{CameraPose, InstanceSpec, ViewAdapter, ViewBackend};

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_str(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn graph() -> (FrameGraph, FrameId) {
    let mut graph = FrameGraph::new();
    let universe = graph
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let terra = graph
        .add_child(
            universe,
            "Terra",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("terra");
    let landing = graph
        .add_child(
            terra,
            "Terra.Landing",
            FrameKind::LandingZone,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("landing");
    (graph, landing)
}

/// A ring field: boxes from 3 m to 200 m out, all around the camera, a few metres
/// up. Deterministic, so two runs have the same scene.
fn field(frame: FrameId, count: u64) -> Vec<InstanceSpec> {
    (0..count)
        .map(|i| {
            let angle = (i as f64) * 2.399_963_229_728_653; // golden angle, radians
            let radius_m = 3.0 + (i % 197) as f64 * 1.0;
            let x = (angle.cos() * radius_m * 1_000.0) as i64;
            let z = (angle.sin() * radius_m * 1_000.0) as i64;
            let y = ((i % 7) as i64 - 2) * 1_000;
            InstanceSpec {
                id: i + 1,
                asset: i,
                position: WorldPos::new(frame, Vec3Mm::new(x, y, z)),
                prev_position: None,
                rotation_q30: None,
                prev_rotation_q30: None,
                shape: None,
                flags: 0,
            }
        })
        .collect()
}

fn main() {
    let sizes = env_str("TRIT_CULL_SIZES", "960x540,64x36");
    let frames = env_u64("TRIT_CULL_FRAMES", 60);
    let instances = env_u64("TRIT_CULL_INSTANCES", 3_000);
    let out = env_str("TRIT_CULL_OUT", "cull.ppm");

    let (graph, landing) = graph();
    let specs = field(landing, instances);
    let mut adapter = ViewAdapter::new(graph);
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);

    println!("{instances} instances around the camera, {frames} frames, yaw 3°/frame");
    let mut wrote = false;
    for size in sizes.split(',') {
        let (w, h) = size.split_once('x').expect("WxH");
        let width: u32 = w.trim().parse().expect("width");
        let height: u32 = h.trim().parse().expect("height");

        let mut on = Swrast::new(width, height);
        let mut off = Swrast::new(width, height).with_culling(false);

        let mut ns_on = Vec::new();
        let mut ns_off = Vec::new();
        let mut last_culled = 0;
        let mut differing_total = 0u64;

        for frame in 0..frames {
            let yaw = (frame as f32 * 3.0) % 360.0;
            let snapshot = adapter
                .build_snapshot(Tick(frame), camera, CameraPose::new(yaw, 0.0), &specs)
                .expect("snapshot");
            let scene = adapter
                .build_frame(snapshot, 0.0, [0.1, 0.12, 0.16, 1.0], Vec::new())
                .expect("frame");

            let started = Instant::now();
            let hash_on = on.submit(&scene).expect("submit on").pixels_hash;
            ns_on.push(started.elapsed().as_nanos() as u64);

            let started = Instant::now();
            let hash_off = off.submit(&scene).expect("submit off").pixels_hash;
            ns_off.push(started.elapsed().as_nanos() as u64);

            last_culled = on.stats().culled;
            let differing = on
                .pixels()
                .iter()
                .zip(off.pixels())
                .filter(|(a, b)| a != b)
                .count();
            differing_total += differing as u64;
            assert_eq!(
                hash_on, hash_off,
                "frame {frame}: culling changed the image ({differing} pixels)"
            );
        }

        let mean = |samples: &[u64]| -> f64 {
            samples.iter().map(|&v| v as f64).sum::<f64>() / samples.len() as f64
        };
        let worst = |samples: &[u64]| -> f64 { *samples.iter().max().unwrap() as f64 };

        println!(
            "{width}x{height}: {last_culled} of {instances} culled before projection, {} triangles drawn",
            on.stats().triangles
        );
        println!(
            "  submit on {:.2} ms (worst {:.2}), off {:.2} ms (worst {:.2}) -> {:.2}x, {} pixels differ",
            mean(&ns_on) / 1e6,
            worst(&ns_on) / 1e6,
            mean(&ns_off) / 1e6,
            worst(&ns_off) / 1e6,
            mean(&ns_off) / mean(&ns_on),
            differing_total
        );

        if !wrote {
            let mut file = std::fs::File::create(&out).expect("create");
            on.write_ppm(&mut file).expect("write ppm");
            wrote = true;
        }
    }
    println!("kept one frame -> {out}");
}
