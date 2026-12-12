//! Rendering switched off while the game keeps running: same ticks, same input,
//! same camera, no frame.
//!
//! ```text
//! cargo run --release -p trit-swrast --example render_toggle_demo
//! TRIT_TOGGLE_OFF_FROM=60 TRIT_TOGGLE_OFF_TO=120 cargo run --release -p trit-swrast --example render_toggle_demo
//! ```
//!
//! Three arms, same scripted walk, same step rate:
//!
//! - always render;
//! - render for a while, switch rendering off, switch it back on;
//! - never render.
//!
//! The claim is that turning rendering off changes *only* whether a frame is
//! drawn: tick count, camera position and — once it is back on — the pixels are
//! the same as the arm that never stopped. `docs/LATENCY.md` §5.32.

use std::time::Instant;

use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_swrast::Swrast;
use trit_view_adapter::InstanceSpec;

const FRAME_NS: u64 = 1_000_000_000 / 120;
const STEP_HZ: u64 = 60;
const WALK_MM_PER_STEP: i64 = 50;
const CLEAR: [f32; 4] = [0.10, 0.12, 0.16, 1.0];

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// What one arm produced.
struct Arm {
    drawn: u64,
    skipped: u64,
    ticks: u64,
    walked_mm: i64,
    hash: u64,
    pixels: Vec<u8>,
    traces: usize,
    loop_ns_per_frame: f64,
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

/// `off` is the half-open frame range `[from, to)` that runs without rendering;
/// `None` means "always render" and `Some((0, frames))` means "never render".
fn run(frames: u64, off: Option<(u64, u64)>, width: u32, height: u32) -> Arm {
    let graph = game_graph();
    let landing = landing(&graph);
    let mut runtime = Runtime::new(
        graph,
        WorldPos::new(landing, Vec3Mm::new(0, 0, 0)),
        0.022,
        89.0,
    )
    .with_fixed_step_hz(STEP_HZ as f64);
    let mut backend = Swrast::new(width, height);
    let blocks = blocks(landing);

    let started = Instant::now();
    for frame in 0..frames {
        let camera = runtime.camera().local_mm;
        backend.set_world_anchor([
            camera.x as f32 / 1000.0,
            camera.y as f32 / 1000.0,
            camera.z as f32 / 1000.0,
        ]);
        let draw = off.is_none_or(|(from, to)| frame < from || frame >= to);
        // The switch itself: one bool, no waiting for the frame in flight.
        runtime.set_render_enabled(draw);
        // One call for both paths: `None` means "this frame was not drawn".
        let rendered = runtime
            .frame_with_dt(&mut backend, &blocks, CLEAR, FRAME_NS, |camera, _| {
                camera.local_mm.x += WALK_MM_PER_STEP
            })
            .expect("frame");
        assert_eq!(rendered.is_some(), draw, "frame {frame} draw flag");
        // Keep the outcome alive: without this the optimizer drops the whole
        // logic path in the never-render arm and the loop cost reads as ~0 ns.
        std::hint::black_box(&rendered);
    }
    // Same reason, for the state the loop accumulated.
    std::hint::black_box(&runtime);
    std::hint::black_box(&backend);
    let elapsed = started.elapsed();

    Arm {
        drawn: runtime.rendered_frames(),
        skipped: runtime.skipped_frames(),
        ticks: runtime.tick_count(),
        walked_mm: runtime.camera().local_mm.x,
        hash: backend.last_hash(),
        pixels: backend.pixels().to_vec(),
        traces: runtime.report().frames,
        loop_ns_per_frame: elapsed.as_secs_f64() * 1e9 / frames as f64,
    }
}

/// Frames that differ at all, and the mean absolute channel delta.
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

/// Same loop but paced to the frame budget: does turning rendering off let the
/// loop hold its rate? `sim_ms` of busy work stands in for the game's tick.
fn paced(
    frames: u64,
    hz: u64,
    render: bool,
    sim_ms: u64,
    width: u32,
    height: u32,
) -> (f64, u64, u64) {
    let frame_ns = 1_000_000_000 / hz;
    let graph = game_graph();
    let landing = landing(&graph);
    let mut runtime = Runtime::new(graph, WorldPos::new(landing, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(STEP_HZ as f64)
        .with_rendering(render);
    let mut backend = Swrast::new(width, height);
    let blocks = blocks(landing);
    let sim_ns = sim_ms * 1_000_000;

    let start = Instant::now();
    for frame in 0..frames {
        let deadline = start + std::time::Duration::from_nanos(frame * frame_ns);
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        let camera = runtime.camera().local_mm;
        backend.set_world_anchor([
            camera.x as f32 / 1000.0,
            camera.y as f32 / 1000.0,
            camera.z as f32 / 1000.0,
        ]);
        // Auto dt here: the paced arm is about what the loop really holds, so the
        // delta has to come from the clock, not from the budget.
        let rendered = runtime
            .frame_with(&mut backend, &blocks, CLEAR, |camera, _| {
                // The game's tick: burn the sim budget, then move.
                let until = Instant::now() + std::time::Duration::from_nanos(sim_ns);
                while Instant::now() < until {
                    std::hint::spin_loop();
                }
                camera.local_mm.x += WALK_MM_PER_STEP;
            })
            .expect("frame");
        std::hint::black_box(&rendered);
    }
    let wall = start.elapsed();
    let held = frames as f64 / wall.as_secs_f64();
    let dropped = runtime.dropped_steps();
    let ticks = runtime.tick_count();
    std::hint::black_box(&backend);
    (held, dropped, ticks)
}

fn main() {
    let frames = env_u64("TRIT_TOGGLE_FRAMES", 180);
    let width = env_u64("TRIT_TOGGLE_W", 960) as u32;
    let height = env_u64("TRIT_TOGGLE_H", 540) as u32;
    let off_from = env_u64("TRIT_TOGGLE_OFF_FROM", 60);
    let off_to = env_u64("TRIT_TOGGLE_OFF_TO", 120).min(frames);

    let always = run(frames, None, width, height);
    let gapped = run(frames, Some((off_from, off_to)), width, height);
    let never = run(frames, Some((0, frames)), width, height);

    println!(
        "{frames} frames {width}x{height} at 120 Hz on a {STEP_HZ} Hz step, walk {WALK_MM_PER_STEP} mm/step"
    );
    println!(
        "gap arm: rendering off for frames {off_from}..{off_to} ({} of {frames})",
        off_to - off_from
    );
    println!();
    println!(
        "{:<8} {:>6} {:>6} {:>6} {:>7} {:>9} {:>12} {:>18}",
        "arm", "drawn", "skips", "ticks", "walked", "traces", "loop ns/frame", "final hash"
    );
    for (name, arm) in [("always", &always), ("gap", &gapped), ("never", &never)] {
        let hash = if arm.drawn == 0 {
            "—".to_string()
        } else {
            format!("{:#018x}", arm.hash)
        };
        println!(
            "{:<8} {:>6} {:>6} {:>6} {:>7} {:>9} {:>12.0} {:>18}",
            name,
            arm.drawn,
            arm.skipped,
            arm.ticks,
            arm.walked_mm,
            arm.traces,
            arm.loop_ns_per_frame,
            hash
        );
    }

    // The claims the section makes, checked rather than printed.
    assert_eq!(
        gapped.ticks, always.ticks,
        "ticks must not care about drawing"
    );
    assert_eq!(never.ticks, always.ticks);
    assert_eq!(gapped.walked_mm, always.walked_mm, "logic kept moving");
    assert_eq!(never.walked_mm, always.walked_mm);
    assert_eq!(gapped.drawn, frames - (off_to - off_from));
    assert_eq!(never.drawn, 0);
    let (differing, mean) = pixel_delta(&always.pixels, &gapped.pixels);
    assert_eq!(
        differing, 0,
        "the frame after the gap must be the same frame"
    );
    assert_eq!(gapped.hash, always.hash);

    println!();
    println!(
        "gap arm vs always: {} px differ (mean |delta| {:.3}/255), same walked distance, same tick count",
        differing, mean
    );
    println!(
        "loop cost: render {:.0} ns/frame, logic only {:.0} ns/frame ({:.1}x cheaper); the rasterizer is the whole difference",
        always.loop_ns_per_frame, never.loop_ns_per_frame,
        always.loop_ns_per_frame / never.loop_ns_per_frame.max(1.0)
    );
    println!(
        "traces: {} frames in the ring for the gap arm (== its drawn frames), {} skipped frames never entered it",
        gapped.traces, gapped.skipped
    );

    // Paced: the case that matters in a real frame budget.
    let sim_ms = env_u64("TRIT_TOGGLE_SIM_MS", 2);
    let budget_ms = 1e3 / 120.0;
    let (held_on, dropped_on, ticks_on) = paced(frames, 120, true, sim_ms, width, height);
    let (held_off, dropped_off, ticks_off) = paced(frames, 120, false, sim_ms, width, height);
    println!();
    println!("paced at 120 Hz ({budget_ms:.2} ms/frame) with {sim_ms} ms of sim per step:");
    println!(
        "  render on : held {held_on:.1} Hz of 120 ({}), dropped steps {dropped_on}, ticks {ticks_on}",
        if held_on < 119.0 { "missed the budget" } else { "on budget" }
    );
    println!(
        "  render off: held {held_off:.1} Hz of 120 ({}), dropped steps {dropped_off}, ticks {ticks_off}",
        if held_off < 119.0 { "missed the budget" } else { "on budget" }
    );
    assert_eq!(dropped_off, 0, "logic alone must not fall behind the step");
    assert!(
        held_off > held_on,
        "turning the rasterizer off must free the loop"
    );
}
