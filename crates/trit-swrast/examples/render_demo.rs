//! Runs the real frame loop with the software rasterizer attached: real pixels out,
//! plus the cost of actually drawing a frame.
//!
//! ```text
//! cargo run --release -p trit-swrast --example render_demo
//! TRIT_RENDER_TWEEN=0 cargo run --release -p trit-swrast --example render_demo
//! TRIT_RENDER_COMPARE=0 TRIT_RENDER_W=640 TRIT_RENDER_H=360 cargo run --release -p trit-swrast --example render_demo
//! ```
//!
//! The camera walks forward on a 60 Hz fixed step; the loop runs at 120 Hz, so
//! every other frame interpolates between two step positions. `TRIT_RENDER_COMPARE=1`
//! renders the frame with the largest tween offset twice — with and without the
//! position interpolation — and reports how many pixels moved. That is
//! `docs/LATENCY.md` §5.17 in pixels instead of millimetres.

use std::fs::File;
use std::io::{BufWriter, Write};

use trit_kernel::prelude::*;
use trit_latency::{LatencyReport, Percentiles, Stage};
use trit_runtime::Runtime;
use trit_swrast::Swrast;
use trit_view_adapter::InstanceSpec;

/// 120 Hz frames on a 60 Hz step: two frames per step.
const FRAME_NS: u64 = 1_000_000_000 / 120;
const STEP_HZ: u64 = 60;
/// 3 m/s of forward walk, so a 25 mm interpolated frame is a few pixels.
const WALK_MM_PER_STEP: i64 = 50;

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_str(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// Which frame to keep the pixels of.
#[derive(Clone, Copy)]
enum Shot {
    /// The frame with the largest tween offset (falls back to the first frame).
    MaxOffset,
    /// A fixed frame index, so two passes can be compared pixel for pixel.
    At(u64),
}

struct Pass {
    pixels: Vec<u8>,
    frame: u64,
    alpha: f32,
    offset_mm: i64,
    submit_ns: Vec<u64>,
    triangles: u32,
    covered_px: u32,
    hash: u64,
    walked_mm: i64,
    report: LatencyReport,
}

fn main() {
    let width = env_u64("TRIT_RENDER_W", 960) as u32;
    let height = env_u64("TRIT_RENDER_H", 540) as u32;
    let frames = env_u64("TRIT_RENDER_FRAMES", 120);
    let tween = env_u64("TRIT_RENDER_TWEEN", 1) != 0;
    let compare = env_u64("TRIT_RENDER_COMPARE", 1) != 0;
    let out = env_str("TRIT_RENDER_OUT", "frame.ppm");

    let probe = render(tween, width, height, frames, Shot::MaxOffset);
    let at = probe.frame;
    let pass = render(tween, width, height, frames, Shot::At(at));
    write_ppm(&out, &pass, width, height);

    let p = Percentiles::from_samples(&pass.submit_ns).expect("frames");
    println!(
        "{frames} frames {width}x{height} at 120 Hz on a {STEP_HZ} Hz step, tween {}, walked {} mm",
        if tween { "on" } else { "off" },
        pass.walked_mm
    );
    println!(
        "raster p50 {:.2} ms, p90 {:.2} ms, max {:.2} ms; {} triangles, {} covered px",
        p.p50 as f64 / 1e6,
        p.p90 as f64 / 1e6,
        p.max as f64 / 1e6,
        pass.triangles,
        pass.covered_px
    );
    // What a real renderer does to the budget. The loop calls `backend.submit`
    // between present-start and present-end, so a software rasteriser lands in
    // the `present` window: `submit` is only frame build + pose latch here. A GPU
    // backend would split differently (command recording in submit, flip/wait in
    // present), which is exactly why the bucket is worth watching.
    let stage_p50 = |stage: Stage| -> f64 {
        pass.report
            .rows
            .iter()
            .find(|row| row.stage == stage)
            .map(|row| row.stats.p50 as f64 / 1e6)
            .unwrap_or(0.0)
    };
    let end = pass.report.end_to_end.p50 as f64 / 1e6;
    println!(
        "frame budget p50: submit (build+latch) {:.2} ms, present (backend.submit) {:.2} ms, end to end {:.2} ms",
        stage_p50(Stage::Submit),
        stage_p50(Stage::Present),
        end
    );
    println!(
        "kept frame {at} (alpha {:.2}, tween offset {} mm) -> {out}",
        pass.alpha, pass.offset_mm
    );

    if compare {
        // Same frame index, same camera, only the render origin differs.
        let other = render(!tween, width, height, frames, Shot::At(at));
        let other_out = format!("{out}.{}", if tween { "stepped" } else { "tweened" });
        write_ppm(&other_out, &other, width, height);
        let (differing, mean) = pixel_delta(&pass.pixels, &other.pixels);
        println!(
            "frame {at}: {differing} pixels differ, mean |delta| {mean:.2}/255 -> {other_out}"
        );
    }
    println!("last frame hash {:#018x}", pass.hash);
}

fn game_graph() -> FrameGraph {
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
    graph
        .add_child(
            terra,
            "Terra.Landing",
            FrameKind::LandingZone,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("landing");
    graph
}

fn landing(graph: &FrameGraph) -> FrameId {
    graph
        .iter()
        .find(|frame| frame.name() == "Terra.Landing")
        .expect("landing")
        .id()
}

/// A field of blocks ahead and to the sides, each one sitting on the reference
/// ground so the plane and the blocks agree on where "down" is.
fn blocks(landing: FrameId) -> Vec<InstanceSpec> {
    (0..11u64)
        .map(|i| {
            let (x, z) = match i % 6 {
                0 => (3_000, 9_000),
                1 => (6_500, 14_000),
                2 => (10_000, 22_000),
                3 => (-2_500, 17_000),
                4 => (-6_000, 28_000),
                _ => (900, 34_000),
            };
            let asset = 100 + i;
            // Same size rule the rasterizer uses: half extent from the asset id.
            let half_m = 0.5 + (asset % 3) as f32 * 0.35;
            let lift_mm = ((half_m - trit_swrast::EYE_M) * 1000.0).round() as i64;
            InstanceSpec {
                id: i + 1,
                asset,
                position: WorldPos::new(landing, Vec3Mm::new(x, lift_mm, z)),
                prev_position: None,
                rotation_q30: None,
                prev_rotation_q30: None,
                shape: None,
                flags: if i == 5 { 1 } else { 0 },
            }
        })
        .collect()
}

fn render(tween: bool, width: u32, height: u32, frames: u64, shot: Shot) -> Pass {
    let graph = game_graph();
    let landing = landing(&graph);
    let mut runtime = Runtime::new(
        graph,
        WorldPos::new(landing, Vec3Mm::new(0, 0, 0)),
        0.022,
        89.0,
    )
    .with_fixed_step_hz(STEP_HZ as f64)
    .with_position_interpolation(tween);
    let mut backend = Swrast::new(width, height);
    let blocks = blocks(landing);

    let mut submit_ns = Vec::with_capacity(frames as usize);
    let mut best = (0u64, i64::MIN, -1.0f32, Vec::new());
    for frame in 0..frames {
        // Anchored to where the camera stood when the frame started: the
        // snapshot is camera-relative, the ground is not.
        let camera = runtime.camera().local_mm;
        backend.set_world_anchor([
            camera.x as f32 / 1000.0,
            camera.y as f32 / 1000.0,
            camera.z as f32 / 1000.0,
        ]);
        let outcome = runtime
            .run_frame_with_dt(
                &mut backend,
                &blocks,
                [0.10, 0.12, 0.16, 1.0],
                FRAME_NS,
                |camera, _| camera.local_mm.x += WALK_MM_PER_STEP,
            )
            .expect("frame");
        submit_ns.push(backend.stats().submit_ns);
        let offset_mm = (outcome.render_camera.local_mm.x - runtime.camera().local_mm.x).abs();
        let keep = match shot {
            Shot::At(index) => frame == index,
            Shot::MaxOffset => offset_mm > best.1,
        };
        if keep {
            best = (frame, offset_mm, outcome.alpha, backend.pixels().to_vec());
        }
    }

    Pass {
        pixels: best.3,
        frame: best.0,
        alpha: best.2,
        offset_mm: best.1,
        submit_ns,
        triangles: backend.stats().triangles,
        covered_px: backend.stats().covered_px,
        hash: backend.last_hash(),
        walked_mm: runtime.camera().local_mm.x,
        report: runtime.report(),
    }
}

fn write_ppm(path: &str, pass: &Pass, width: u32, height: u32) {
    let mut out = BufWriter::new(File::create(path).expect("create ppm"));
    write!(out, "P6\n{width} {height}\n255\n").expect("header");
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for pixel in pass.pixels.as_chunks::<4>().0 {
        rgb.extend_from_slice(&pixel[..3]);
    }
    out.write_all(&rgb).expect("pixels");
}

fn pixel_delta(a: &[u8], b: &[u8]) -> (usize, f64) {
    let mut differing = 0usize;
    let mut total = 0f64;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let mut delta = 0u32;
        for c in 0..3 {
            delta += (pa[c] as i32 - pb[c] as i32).unsigned_abs();
        }
        if delta > 0 {
            differing += 1;
        }
        total += delta as f64;
    }
    let mean = total / (a.len() as f64 / 4.0 * 3.0);
    (differing, mean)
}
