//! Do the loop and the render thread help or hurt each other when both ask for a
//! higher priority? One process, one combination, one knobs pair:
//!
//! ```text
//! TRIT_TP_LOOP=1 TRIT_TP_RENDER=1 cargo run --release -p trit-swrast --example thread_priority_demo
//! ```
//!
//! `TRIT_TP_LOOP` raises the loop thread, `TRIT_TP_RENDER` the render thread, both
//! to `AboveNormal` (the level §5.26 found sufficient; `High` is left to the
//! priority demo). Run each combination in its own process and interleave
//! `00, 10, 01, 11, 11, 01, 10, 00` — priority cannot be handed back, so a single
//! process cannot measure more than one combination honestly.
//!
//! The arms here are not sync-vs-threaded (that is `render_thread_demo`); every
//! arm renders on the worker, and what changes is only who gets the scheduler's
//! attention.

use std::time::{Duration, Instant};

use trit_kernel::prelude::*;
use trit_latency::Percentiles;
use trit_runtime::Runtime;
use trit_sched::{set_current_thread_priority, ThreadPriority};
use trit_swrast::{now_ns, RenderThread, Swrast};
use trit_view_adapter::InstanceSpec;

const FRAME_NS: u64 = 1_000_000_000 / 120;
const STEP_HZ: u64 = 60;
const WALK_MM_PER_STEP: i64 = 50;

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_flag(key: &str) -> bool {
    std::env::var(key).is_ok_and(|value| value != "0")
}

fn scenario() -> (FrameGraph, FrameId, Vec<InstanceSpec>) {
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
    let blocks = (0..11u64)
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
            let half_m = 0.5 + (asset % 3) as f32 * 0.35;
            InstanceSpec {
                id: i + 1,
                asset,
                position: WorldPos::new(
                    landing,
                    Vec3Mm::new(
                        x,
                        ((half_m - trit_swrast::EYE_M) * 1000.0).round() as i64,
                        z,
                    ),
                ),
                prev_position: None,
                rotation_q30: None,
                prev_rotation_q30: None,
                shape: None,
                flags: if i == 5 { 1 } else { 0 },
            }
        })
        .collect();
    (graph, landing, blocks)
}

fn pace(start: Instant, frame: u64) {
    let deadline = start + Duration::from_nanos(FRAME_NS * frame);
    let now = Instant::now();
    if deadline > now {
        std::thread::sleep(deadline - now);
    }
}

fn main() {
    let width = env_u64("TRIT_TP_W", 960) as u32;
    let height = env_u64("TRIT_TP_H", 540) as u32;
    let frames = env_u64("TRIT_TP_FRAMES", 240);
    let loop_wanted = env_flag("TRIT_TP_LOOP");
    let render_wanted = env_flag("TRIT_TP_RENDER");

    let loop_note = if loop_wanted {
        match set_current_thread_priority(ThreadPriority::AboveNormal) {
            Ok(()) => "applied".to_string(),
            Err(error) => format!("refused: {error}"),
        }
    } else {
        "inherited".to_string()
    };

    let (graph, landing, blocks) = scenario();
    let mut runtime = Runtime::new(graph, WorldPos::new(landing, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(STEP_HZ as f64)
        .with_position_interpolation(true);
    let mut backend = if render_wanted {
        RenderThread::spawn_with_setup(Swrast::new(width, height), || {
            let note = match set_current_thread_priority(ThreadPriority::AboveNormal) {
                Ok(()) => "applied".to_string(),
                Err(error) => format!("refused: {error}"),
            };
            println!("render thread priority: {note}");
        })
    } else {
        println!("render thread priority: inherited");
        RenderThread::spawn(Swrast::new(width, height))
    };

    let mut loop_ns = Vec::with_capacity(frames as usize);
    let mut age_ns = Vec::with_capacity(frames as usize);
    let start = Instant::now();
    for frame in 0..frames {
        pace(start, frame);
        let camera = runtime.camera().local_mm;
        backend.set_world_anchor([
            camera.x as f32 / 1000.0,
            camera.y as f32 / 1000.0,
            camera.z as f32 / 1000.0,
        ]);
        let before = Instant::now();
        runtime
            .run_frame_with_dt(
                &mut backend,
                &blocks,
                [0.10, 0.12, 0.16, 1.0],
                FRAME_NS,
                |c, _| c.local_mm.x += WALK_MM_PER_STEP,
            )
            .expect("frame");
        let mut newest = None;
        while let Some(done) = backend.try_take() {
            newest = Some(done);
        }
        loop_ns.push(before.elapsed().as_nanos() as u64);
        if let Some(done) = newest {
            age_ns.push(done.age_ns(now_ns()));
        }
    }
    let wall = start.elapsed();
    let stats = backend.stats();
    backend.shutdown();
    if let Some(done) = backend.try_take() {
        age_ns.push(done.age_ns(now_ns()));
    }

    let pct = |samples: &[u64]| Percentiles::from_samples(samples).expect("samples");
    let lo = pct(&loop_ns);
    let age = pct(&age_ns);
    println!(
        "loop {} | render {} | {frames} frames {width}x{height}, {:.1} fps",
        loop_note,
        if render_wanted {
            "applied"
        } else {
            "inherited"
        },
        frames as f64 / wall.as_secs_f64()
    );
    println!(
        "loop CPU p50 {:.3} ms  p90 {:.3} ms | pixel age p50 {:.2} ms  p90 {:.2} ms | drawn {} dropped {} stale {}",
        lo.p50 as f64 / 1e6,
        lo.p90 as f64 / 1e6,
        age.p50 as f64 / 1e6,
        age.p90 as f64 / 1e6,
        stats.rendered,
        stats.dropped,
        stats.stale
    );
}
