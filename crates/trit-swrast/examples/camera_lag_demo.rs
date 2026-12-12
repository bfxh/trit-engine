//! Camera lag: stepped, interpolated, extrapolated — in millimetres and in pixels.
//!
//! ```text
//! cargo run --release -p trit-swrast --example camera_lag_demo
//! ```
//!
//! The scenario is a 60 Hz world under a 120 Hz frame loop: walk forward 40 steps,
//! reverse for 20, stop. Because the walk is scripted, the camera position the
//! display *should* show at any moment is known exactly — it is `last step +
//! alpha × that step's velocity` — so the error of each policy is measurable
//! instead of argued about.
//!
//! Three policies:
//!
//! - `step`: no interpolation. The camera jumps a whole step per step.
//! - `lerp`: `prev + alpha · (cur − prev)`. Smooth, but one whole step late.
//! - `extrap`: `cur + alpha · (cur − prev)`. Exact at constant velocity; overshoots
//!   by up to a full step whenever the velocity changes.
//!
//! Then the same policy pair is rendered to pixels for one mid-cruise frame, and
//! the image shift is measured by brute force instead of assumed.

use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_swrast::Swrast;
use trit_view_adapter::{HashBackend, InstanceSpec};

const FRAME_NS: u64 = 1_000_000_000 / 120;
const WALK_MM: i64 = 50;
const FORWARD_STEPS: u64 = 40;
const REVERSE_STEPS: u64 = 20;
/// 40 forward + 20 back + 10 stopped, two frames per step, plus one frame.
const FRAMES: usize = 141;

#[derive(Clone, Copy, PartialEq)]
enum Policy {
    Step,
    Lerp,
    Extrap,
}

/// Signed velocity of step `tick`, in millimetres per step.
fn velocity(tick: u64) -> i64 {
    if tick < FORWARD_STEPS {
        WALK_MM
    } else if tick < FORWARD_STEPS + REVERSE_STEPS {
        -WALK_MM
    } else {
        0
    }
}

struct Sample {
    tick: u64,
    alpha: f32,
    /// Rendered position minus the position the display should show, in mm.
    error_mm: f64,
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
    // A couple of blocks to look at when the frame is rendered to pixels.
    let blocks = [9_000i64, 18_000, 27_000]
        .iter()
        .enumerate()
        .map(|(index, z)| InstanceSpec {
            id: index as u64 + 1,
            asset: 100 + index as u64,
            position: WorldPos::new(
                landing,
                Vec3Mm::new(3_000 - index as i64 * 1_500, -3_500, *z),
            ),
            prev_position: None,
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: None,
            flags: 0,
        })
        .collect();
    (graph, landing, blocks)
}

fn runtime(policy: Policy) -> Runtime {
    let (graph, landing, _) = scenario();
    Runtime::new(graph, WorldPos::new(landing, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_ns(1_000_000_000 / 60)
        .with_position_interpolation(policy != Policy::Step)
        .with_camera_extrapolation(policy == Policy::Extrap)
}

/// Runs the scripted walk and returns the per-frame error of one policy.
fn samples(policy: Policy) -> Vec<Sample> {
    let (_, _, blocks) = scenario();
    let mut runtime = runtime(policy);
    let mut backend = HashBackend::default();
    let mut out = Vec::with_capacity(FRAMES);
    let mut tick = 0u64;
    for _ in 0..FRAMES {
        let outcome = runtime
            .run_frame_with_dt(
                &mut backend,
                &blocks,
                [0.10, 0.12, 0.16, 1.0],
                FRAME_NS,
                |camera, step| camera.local_mm.x += velocity(step.tick.0),
            )
            .expect("frame");
        tick += outcome.steps as u64;
        let alpha = outcome.alpha as f64;
        let truth = runtime.camera().local_mm.x as f64 + alpha * velocity(tick) as f64;
        out.push(Sample {
            tick,
            alpha: outcome.alpha,
            error_mm: outcome.render_camera.local_mm.x as f64 - truth,
        });
    }
    out
}

struct Summary {
    cruise_mean: f64,
    cruise_abs: f64,
    cruise_lag_ms: f64,
    reverse_peak: f64,
    stop_peak: f64,
    rms: f64,
}

fn window(samples: &[Sample], from: u64, to: u64) -> Vec<f64> {
    samples
        .iter()
        .filter(|sample| sample.tick >= from && sample.tick < to)
        .map(|sample| sample.error_mm)
        .collect()
}

fn summarize(samples: &[Sample]) -> Summary {
    let cruise = window(samples, 10, 35);
    let reverse = window(samples, FORWARD_STEPS, FORWARD_STEPS + 3);
    let stop = window(
        samples,
        FORWARD_STEPS + REVERSE_STEPS,
        FORWARD_STEPS + REVERSE_STEPS + 3,
    );
    let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
    let abs_mean =
        |values: &[f64]| values.iter().map(|value| value.abs()).sum::<f64>() / values.len() as f64;
    let peak = |values: &[f64]| values.iter().fold(0f64, |worst, v| worst.max(v.abs()));
    let speed_mm_s = WALK_MM as f64 * 60.0;
    Summary {
        cruise_mean: mean(&cruise),
        cruise_abs: abs_mean(&cruise),
        cruise_lag_ms: mean(&cruise) / speed_mm_s * 1000.0,
        reverse_peak: peak(&reverse),
        stop_peak: peak(&stop),
        rms: (samples.iter().map(|s| s.error_mm.powi(2)).sum::<f64>() / samples.len() as f64)
            .sqrt(),
    }
}

fn main() {
    let arms = [Policy::Step, Policy::Lerp, Policy::Extrap];
    let data: Vec<(Policy, Vec<Sample>)> = arms.iter().map(|p| (*p, samples(*p))).collect();
    let summary: Vec<Summary> = data.iter().map(|(_, s)| summarize(s)).collect();

    println!(
        "60 Hz step under 120 Hz frames: 40 steps forward (+50 mm), {REVERSE_STEPS} back, 10 stopped, {FRAMES} frames"
    );
    println!(
        "{:<30} {:>10} {:>10} {:>10}",
        "error vs truth", "step", "lerp", "extrap"
    );
    let print_row = |label: &str, pick: &dyn Fn(&Summary) -> f64, unit: &str, signed: bool| {
        let cell = |value: f64| {
            if signed {
                format!("{value:+.1}")
            } else {
                format!("{value:.1}")
            }
        };
        println!(
            "{:<30} {:>10} {:>10} {:>10}",
            format!("{label} ({unit})"),
            cell(pick(&summary[0])),
            cell(pick(&summary[1])),
            cell(pick(&summary[2]))
        );
    };
    print_row("cruise mean error", &|s| s.cruise_mean, "mm", true);
    print_row("cruise mean |error|", &|s| s.cruise_abs, "mm", false);
    print_row("cruise lag", &|s| s.cruise_lag_ms, "ms", true);
    print_row("reversal peak |error|", &|s| s.reverse_peak, "mm", false);
    print_row("stop peak |error|", &|s| s.stop_peak, "mm", false);
    print_row("all frames rms", &|s| s.rms, "mm", false);

    // Per-frame detail around the reversal, where the policies disagree most.
    println!();
    println!(
        "{:<5} {:>6} {:>9} {:>9} {:>9} {:>9}",
        "tick", "alpha", "step", "lerp", "extrap", "truth-cur"
    );
    for index in 0..FRAMES {
        let sample = &data[1].1[index];
        if sample.tick + 1 < FORWARD_STEPS || sample.tick > FORWARD_STEPS + 3 {
            continue;
        }
        println!(
            "{:<5} {:>6.2} {:>+9.1} {:>+9.1} {:>+9.1} {:>+9.1}",
            sample.tick,
            sample.alpha,
            data[0].1[index].error_mm,
            data[1].1[index].error_mm,
            data[2].1[index].error_mm,
            sample.alpha as f64 * velocity(sample.tick) as f64
        );
    }

    // Pixels: one mid-cruise frame, lerp vs extrap, same everything else.
    let (lerp_pixels, lerp_alpha, lerp_hash) = render_frame(Policy::Lerp);
    let (extrap_pixels, extrap_alpha, extrap_hash) = render_frame(Policy::Extrap);
    let (differing, mean) = pixel_delta(&lerp_pixels, &extrap_pixels);
    let (shift, shift_cost) = best_shift(&lerp_pixels, &extrap_pixels, 960, 540);
    println!();
    println!(
        "mid-cruise frame: alpha {lerp_alpha:.2}/{extrap_alpha:.2}, {differing} pixels differ, mean |delta| {mean:.2}/255"
    );
    println!(
        "best horizontal shift of the world: {shift:+} px (mean |delta| {shift_cost:.2}/255 at that shift)"
    );
    println!("hashes: lerp {lerp_hash:#018x}, extrap {extrap_hash:#018x}");
    write_ppm("camera_extrap.ppm", &extrap_pixels);
    println!("wrote camera_extrap.ppm");
}

/// Renders the frame at alpha 0.5 mid-cruise (21 frames: ten steps, odd frame
/// count leaves the accumulator half full).
fn render_frame(policy: Policy) -> (Vec<u8>, f32, u64) {
    let (_, _, blocks) = scenario();
    let mut runtime = runtime(policy);
    let mut backend = Swrast::new(960, 540);
    let mut alpha = 0.0;
    for _ in 0..21 {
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
                |camera, step| camera.local_mm.x += velocity(step.tick.0),
            )
            .expect("frame");
        alpha = outcome.alpha;
    }
    (backend.pixels().to_vec(), alpha, backend.last_hash())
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
    (differing, total / (a.len() as f64 / 4.0 * 3.0))
}

/// Brute-force horizontal shift that best maps `b` back onto `a`.
fn best_shift(a: &[u8], b: &[u8], width: u32, height: u32) -> (i32, f64) {
    let mut best = (0i32, f64::INFINITY);
    for shift in -12i32..=12 {
        let mut total = 0f64;
        let mut count = 0f64;
        for y in 0..height {
            for x in 0..width {
                let source = x as i32 + shift;
                if source < 0 || source >= width as i32 {
                    continue;
                }
                let ia = ((y * width + x) * 4) as usize;
                let ib = ((y * width + source as u32) * 4) as usize;
                total += (a[ia] as i32 - b[ib] as i32).abs() as f64;
                count += 1.0;
            }
        }
        let cost = total / count;
        if cost < best.1 {
            best = (shift, cost);
        }
    }
    best
}

fn write_ppm(path: &str, pixels: &[u8]) {
    use std::io::Write;
    let mut out = std::io::BufWriter::new(std::fs::File::create(path).expect("create ppm"));
    write!(out, "P6\n960 540\n255\n").expect("header");
    let mut rgb = Vec::with_capacity(pixels.len() / 4 * 3);
    for pixel in pixels.as_chunks::<4>().0 {
        rgb.extend_from_slice(&pixel[..3]);
    }
    out.write_all(&rgb).expect("pixels");
}
