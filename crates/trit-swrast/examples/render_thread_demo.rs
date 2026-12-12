//! The same frame loop, two backends: the rasterizer on the loop thread (M1.40)
//! and the rasterizer on its own thread (M1.41).
//!
//! ```text
//! cargo run --release -p trit-swrast --example render_thread_demo
//! TRIT_THREAD_W=640 TRIT_THREAD_H=360 cargo run --release -p trit-swrast --example render_thread_demo
//! ```
//!
//! Both arms run the same 120 Hz scenario — 60 Hz fixed step, camera walking at
//! 3 m/s, 11 cubes — and are paced against the wall clock instead of free-running,
//! because "can the loop hold 120 Hz while the frame is being drawn" is a
//! wall-clock question. The threaded arm hands each frame to
//! [`trit_swrast::RenderThread`] and collects the newest finished frame; the
//! synchronous arm draws inline, exactly as M1.40 did.
//!
//! Reported per arm: loop CPU per frame (everything except the pacing sleep),
//! wall-clock frame rate, how old the pixels were when the loop got them, frames
//! drawn / dropped / stale. Then the two arms' pixels are compared frame by
//! frame: threading may change *when* a frame arrives, never *what* it contains.

use std::time::{Duration, Instant};

use trit_kernel::prelude::*;
use trit_latency::Percentiles;
use trit_runtime::Runtime;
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

struct Arm {
    name: &'static str,
    loop_ns: Vec<u64>,
    age_ns: Vec<u64>,
    drawn: u64,
    dropped: u64,
    stale: u64,
    wall: Duration,
    hashes: Vec<(u64, u64)>,
    pixels: Option<(u64, Vec<u8>)>,
    walked_mm: i64,
}

fn main() {
    let width = env_u64("TRIT_THREAD_W", 960) as u32;
    let height = env_u64("TRIT_THREAD_H", 540) as u32;
    let frames = env_u64("TRIT_THREAD_FRAMES", 240);
    let out = std::env::var("TRIT_THREAD_OUT").unwrap_or_else(|_| "threaded.ppm".to_string());

    let sync = run_sync(width, height, frames);
    let threaded = run_threaded(width, height, frames);
    write_ppm(&out, &threaded, width, height);

    let p50 = |samples: &[u64]| -> f64 {
        Percentiles::from_samples(samples).map_or(f64::NAN, |p| p.p50 as f64 / 1e6)
    };
    let p90 = |samples: &[u64]| -> f64 {
        Percentiles::from_samples(samples).map_or(f64::NAN, |p| p.p90 as f64 / 1e6)
    };
    let fps = |arm: &Arm| frames as f64 / arm.wall.as_secs_f64();

    println!("{frames} frames {width}x{height} at 120 Hz on a {STEP_HZ} Hz step, wall-clock paced");
    println!("{:<26} {:>10} {:>10}", "", sync.name, threaded.name);
    println!(
        "{:<26} {:>10.2} {:>10.2}",
        "loop CPU p50 (ms)",
        p50(&sync.loop_ns),
        p50(&threaded.loop_ns)
    );
    println!(
        "{:<26} {:>10.2} {:>10.2}",
        "loop CPU p90 (ms)",
        p90(&sync.loop_ns),
        p90(&threaded.loop_ns)
    );
    println!(
        "{:<26} {:>10.1} {:>10.1}",
        "wall fps",
        fps(&sync),
        fps(&threaded)
    );
    println!(
        "{:<26} {:>10.2} {:>10.2}",
        "pixel age p50 (ms)",
        p50(&sync.age_ns),
        p50(&threaded.age_ns)
    );
    println!(
        "{:<26} {:>10.2} {:>10.2}",
        "pixel age p90 (ms)",
        p90(&sync.age_ns),
        p90(&threaded.age_ns)
    );
    println!(
        "{:<26} {:>10} {:>10}",
        "frames drawn", sync.drawn, threaded.drawn
    );
    println!(
        "{:<26} {:>10} {:>10}",
        "frames dropped", sync.dropped, threaded.dropped
    );
    println!(
        "{:<26} {:>10} {:>10}",
        "frames stale", sync.stale, threaded.stale
    );
    println!("walked {} mm / {} mm", sync.walked_mm, threaded.walked_mm);

    // "The loop holds 120 Hz" is a premise of this demo, not a result. When an arm
    // cannot hold it, its pixel age describes a loop that was already late — do
    // not read that column as the lower-latency path.
    let hz = 1e9 / FRAME_NS as f64;
    for (arm, label) in [(&sync, "sync"), (&threaded, "threaded")] {
        if fps(arm) < hz * 0.98 {
            println!(
                "note: the {label} arm ran at {:.1} fps ({:.2} ms/frame vs {:.2} ms budget) — it \
                 did not hold the frame rate, so its pixel age is a late loop's age",
                fps(arm),
                1e3 / fps(arm),
                1e3 / hz
            );
        }
    }

    // Every frame the threaded arm actually got must be byte-identical to the
    // synchronous render of the same frame id.
    let mut compared = 0usize;
    let mut differing = 0usize;
    for (frame_id, hash) in &threaded.hashes {
        if let Some((_, expect)) = sync.hashes.iter().find(|(id, _)| id == frame_id) {
            compared += 1;
            if expect != hash {
                differing += 1;
            }
        }
    }
    println!("pixels identical: {compared} frames compared, {differing} differ (hash only)");
    if let (Some((sync_id, sync_px)), Some((thread_id, thread_px))) =
        (&sync.pixels, &threaded.pixels)
    {
        let (count, mean) = pixel_delta(sync_px, thread_px);
        println!(
            "same-frame pixel check: sync frame {sync_id} vs threaded frame {thread_id}, \
             {count} pixels differ, mean |delta| {mean:.3}/255"
        );
    }
    println!(
        "kept threaded frame {} -> {out} (hash {:#018x})",
        threaded.pixels.as_ref().map_or(0, |(id, _)| *id),
        threaded.hashes.last().map_or(0, |(_, hash)| *hash)
    );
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

/// Pace `frame` against a 120 Hz grid; returns the time actually spent in sleep.
fn pace(start: Instant, frame: u64) {
    let deadline = start + Duration::from_nanos(FRAME_NS * frame);
    let now = Instant::now();
    if deadline > now {
        std::thread::sleep(deadline - now);
    }
}

fn run_sync(width: u32, height: u32, frames: u64) -> Arm {
    let (graph, landing, blocks) = scenario();
    let mut runtime = Runtime::new(graph, WorldPos::new(landing, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(STEP_HZ as f64)
        .with_position_interpolation(true);
    let mut backend = Swrast::new(width, height);

    let mut arm = Arm {
        name: "sync",
        loop_ns: Vec::with_capacity(frames as usize),
        age_ns: Vec::with_capacity(frames as usize),
        drawn: 0,
        dropped: 0,
        stale: 0,
        wall: Duration::ZERO,
        hashes: Vec::with_capacity(frames as usize),
        pixels: None,
        walked_mm: 0,
    };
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
        let render_ns = backend.stats().submit_ns;
        let elapsed = before.elapsed().as_nanos() as u64;
        arm.loop_ns.push(elapsed);
        // Inline rendering: the pixels cannot be shown before `submit` returns,
        // so the age of what the display would get is the render time itself.
        arm.age_ns.push(render_ns);
        arm.drawn += 1;
        arm.hashes.push((frame, backend.last_hash()));
    }
    arm.wall = start.elapsed();
    arm.walked_mm = runtime.camera().local_mm.x;
    arm.pixels = Some((frames - 1, backend.pixels().to_vec()));
    arm
}

fn run_threaded(width: u32, height: u32, frames: u64) -> Arm {
    let (graph, landing, blocks) = scenario();
    let mut runtime = Runtime::new(graph, WorldPos::new(landing, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(STEP_HZ as f64)
        .with_position_interpolation(true);
    let mut backend = RenderThread::spawn(Swrast::new(width, height));

    let mut arm = Arm {
        name: "thread",
        loop_ns: Vec::with_capacity(frames as usize),
        age_ns: Vec::with_capacity(frames as usize),
        drawn: 0,
        dropped: 0,
        stale: 0,
        wall: Duration::ZERO,
        hashes: Vec::with_capacity(frames as usize),
        pixels: None,
        walked_mm: 0,
    };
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
        // Present: take the newest finished frame. Taking all of them would be a
        // lie — a display shows one, and the older ones are already late.
        let mut newest = None;
        while let Some(done) = backend.try_take() {
            newest = Some(done);
        }
        let elapsed = before.elapsed().as_nanos() as u64;
        arm.loop_ns.push(elapsed);
        if let Some(done) = newest {
            arm.age_ns.push(done.age_ns(now_ns()));
            arm.hashes
                .push((done.output.frame_id, done.output.pixels_hash));
            arm.pixels = done.pixels.map(|pixels| (done.output.frame_id, pixels));
        }
    }
    arm.wall = start.elapsed();
    let stats = backend.stats();
    backend.shutdown();
    // The pending frame is drawn during shutdown; collect it so the last frame
    // of the run is not silently missing from the comparison.
    if let Some(done) = backend.try_take() {
        arm.hashes
            .push((done.output.frame_id, done.output.pixels_hash));
        arm.pixels = done.pixels.map(|pixels| (done.output.frame_id, pixels));
    }
    arm.drawn = stats.rendered;
    arm.dropped = stats.dropped;
    arm.stale = stats.stale;
    arm.walked_mm = runtime.camera().local_mm.x;
    arm
}

fn write_ppm(path: &str, arm: &Arm, width: u32, height: u32) {
    use std::io::Write;
    let Some((_, pixels)) = &arm.pixels else {
        return;
    };
    let mut out = std::io::BufWriter::new(std::fs::File::create(path).expect("create ppm"));
    write!(out, "P6\n{width} {height}\n255\n").expect("header");
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for pixel in pixels.as_chunks::<4>().0 {
        rgb.extend_from_slice(&pixel[..3]);
    }
    out.write_all(&rgb).expect("pixels");
}

fn pixel_delta(a: &[u8], b: &[u8]) -> (usize, f64) {
    if a.len() != b.len() {
        return (usize::MAX, f64::NAN);
    }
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
    (differing, total / (a.len() as f64 / 4.0 * 3.0))
}
