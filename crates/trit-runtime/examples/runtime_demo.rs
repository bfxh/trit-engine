//! Drives the real frame loop and reports what it costs.
//!
//! ```text
//! cargo run -p trit-runtime --example runtime_demo
//! TRIT_RUNTIME_SMOOTH=0.5 TRIT_RUNTIME_HZ=60 cargo run -p trit-runtime --example runtime_demo
//! TRIT_RUNTIME_HZ=120 TRIT_RUNTIME_STEP_HZ=60 TRIT_RUNTIME_TWEEN=0 cargo run -p trit-runtime --example runtime_demo
//! ```
//!
//! Not a model: the loop is paced for real (busy-wait to the frame deadline), the
//! game tick inside each step really burns its time, and the pointer is a 1 kHz
//! device whose report lands inside the step. Three things are measured:
//!
//! - late latch vs polling at tick start (the loop's ordering), at 120 Hz;
//! - the loop's own cost outside the tick;
//! - frame-rate independence: the same two seconds of wall time at 120 Hz and at
//!   60 Hz must move the camera and the aim the same distance, because the world
//!   runs on a fixed 120 Hz step rather than once per frame;
//! - camera position interpolation: with more frames than steps the raw camera
//!   jumps a whole step every other frame while the shown camera moves every
//!   frame. `TRIT_RUNTIME_TWEEN=0` turns the interpolation off to see the jump.

use std::time::{Duration, Instant};

use trit_kernel::prelude::*;
use trit_latency::{Percentiles, Stage};
use trit_runtime::{coalesce_pointer, Runtime};
use trit_view_adapter::{
    FrameOutput, HashBackend, InputEvent, InputKind, InstanceSpec, PointerSample, SceneFrame,
    ViewBackend, ViewError,
};

const SENSITIVITY_DEG_PER_PX: f32 = 0.022;
/// 0.25 px/ms = 250 px/s of slow tracking, a normal strafe-aim speed.
const VELOCITY_PX_PER_MS: f32 = 0.25;
/// Pointer report period: 1 kHz, the common gaming-mouse setting.
const DEVICE_NS: u64 = 1_000_000;
/// How far the fake player moves per simulation step.
const STEP_MM: i64 = 3;
/// The loop's own spiral guard; mirrored here so the device model knows which
/// frames will run a tick.
const MAX_STEPS: u64 = 8;

/// Pointer channel on top of the hashing backend: submission stays the same, the
/// device just reports a new sample every frame.
struct MouseBackend {
    inner: HashBackend,
    /// The fold of every report since the last frame: what the loop consumes.
    pointer: Option<PointerSample>,
    /// Discrete events queued since the last frame.
    events: Vec<InputEvent>,
}

impl MouseBackend {
    fn new() -> Self {
        Self {
            inner: HashBackend::default(),
            pointer: None,
            events: Vec::new(),
        }
    }

    fn key(&mut self, frame_id: u64, text: &str) {
        self.events.push(InputEvent {
            frame_id,
            kind: InputKind::Key,
            hit: None,
            text: Some(text.to_string()),
        });
    }

    /// One device report. A frame consumes a single sample, so everything that
    /// arrived since the last frame is folded here.
    fn report(&mut self, sample: PointerSample) {
        self.pointer = Some(coalesce_pointer(self.pointer, sample));
    }
}

impl ViewBackend for MouseBackend {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        self.inner.submit(frame)
    }

    fn latest_pointer(&self) -> Option<PointerSample> {
        self.pointer
    }

    fn drain_input(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.events)
    }
}

fn graph() -> FrameGraph {
    let mut frames = FrameGraph::new();
    let universe = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let sol = frames
        .add_child(
            universe,
            "Sol",
            FrameKind::StarSystem,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("sol");
    let terra = frames
        .add_child(
            sol,
            "Terra",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::new(149_597_870_700_000, 0, 0)),
        )
        .expect("terra");
    frames
        .add_child(
            terra,
            "Terra.Landing",
            FrameKind::LandingZone,
            FrameTransform::from_translation(Vec3Mm::new(0, 6_371_000_000, 0)),
        )
        .expect("landing");
    frames
}

fn landing(frames: &FrameGraph) -> FrameId {
    frames
        .iter()
        .find(|frame| frame.name() == "Terra.Landing")
        .expect("landing")
        .id()
}

fn instances(frames: &FrameGraph) -> Vec<InstanceSpec> {
    let landing = landing(frames);
    (0..8)
        .map(|i| InstanceSpec {
            id: i + 1,
            asset: 100 + i,
            position: WorldPos::new(landing, Vec3Mm::new(12_000 + i as i64 * 500, 0, 0)),
            prev_position: None,
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: None,
            flags: 0,
        })
        .collect()
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// Stand-in for the game's simulation: real work, real time.
fn spin(ns: u64) {
    let until = Instant::now() + Duration::from_nanos(ns);
    while Instant::now() < until {
        std::hint::spin_loop();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SampleWhen {
    /// Polled after the tick, stamped with the moment the device reported.
    AfterTick,
    /// The old shape: the sample was taken when the tick started.
    AtTickStart,
}

/// What one run moved.
struct Summary {
    distance_mm: i64,
    yaw_deg: f32,
    steps: u64,
}

fn main() {
    let frames = env_u64("TRIT_RUNTIME_FRAMES", 240);
    let sim_ns = env_u64("TRIT_RUNTIME_SIM_MS", 2) * 1_000_000;
    let hz = env_u64("TRIT_RUNTIME_HZ", 120);
    let step_hz = env_u64("TRIT_RUNTIME_STEP_HZ", 120);
    let compare = env_u64("TRIT_RUNTIME_COMPARE", 1) != 0;
    let compare_rates = env_u64("TRIT_RUNTIME_COMPARE_RATES", 1) != 0;
    let tween = env_u64("TRIT_RUNTIME_TWEEN", 1) != 0;
    let compare_tween = env_u64("TRIT_RUNTIME_COMPARE_TWEEN", 1) != 0;
    let smoothing = std::env::var("TRIT_RUNTIME_SMOOTH")
        .ok()
        .and_then(|value| value.parse::<f32>().ok());

    println!(
        "{frames} frames at {hz} Hz, {:.1} ms sim step at {step_hz} Hz, 1 kHz pointer, 8 instances",
        sim_ns as f64 / 1e6
    );
    let late = run(
        "poll after tick (late latch)",
        SampleWhen::AfterTick,
        frames,
        sim_ns,
        hz,
        step_hz,
        None,
        tween,
    );
    if compare {
        run(
            "poll at tick start (stale)",
            SampleWhen::AtTickStart,
            frames,
            sim_ns,
            hz,
            step_hz,
            None,
            tween,
        );
    }
    if let Some(alpha) = smoothing {
        run(
            &format!("late latch + smoothing alpha={alpha}"),
            SampleWhen::AfterTick,
            frames,
            sim_ns,
            hz,
            step_hz,
            Some(alpha),
            tween,
        );
    }
    if compare_rates {
        // Same wall time, half the frames. The world must not notice.
        let slow_hz = hz / 2;
        let slow_frames = frames / 2;
        println!("frame-rate independence: same {:.2} s of wall time, {hz} Hz vs {slow_hz} Hz pacing, fixed {step_hz} Hz step", frames as f64 / hz as f64);
        let slow = run(
            &format!("{slow_hz} Hz pacing"),
            SampleWhen::AfterTick,
            slow_frames,
            sim_ns,
            slow_hz,
            step_hz,
            None,
            tween,
        );
        println!(
            "  {hz} Hz: {} mm, {:.2} deg, {} steps | {slow_hz} Hz: {} mm, {:.2} deg, {} steps",
            late.distance_mm, late.yaw_deg, late.steps, slow.distance_mm, slow.yaw_deg, slow.steps
        );
        println!(
            "  diff: {} mm, {:.3} deg",
            slow.distance_mm - late.distance_mm,
            slow.yaw_deg - late.yaw_deg
        );
    }
    if compare_tween {
        println!("camera position interpolation: 120 Hz frames on a 60 Hz step, 120 frames");
        for tweened in [true, false] {
            let (stepped, shown_min, shown_max, walked) = tween_compare(tweened);
            println!(
                "  tween {:3}: shown moves {shown_min}..{shown_max} mm/frame (stutter {}), stepped jumps {stepped}, camera walked {walked} mm",
                if tweened { "on" } else { "off" },
                shown_max - shown_min
            );
        }
        println!();
    }
}

/// Per-frame camera movement with the position interpolation on and off.
///
/// A camera walking at constant speed should move the same distance every frame.
/// Stepped per 60 Hz step on a 120 Hz loop, it moves 50 mm every other frame and
/// nothing in between — and because instances are camera-relative, a *static*
/// object inherits exactly that stutter. The tween flattens it; the walked
/// distance must not change. No pacing and no pointer: only the path matters.
fn tween_compare(tween: bool) -> (i64, i64, i64, i64) {
    let frame_ns = 1_000_000_000 / 120;
    let step_ns = 1_000_000_000 / 60;
    let start_mm = 10_000;
    let base = graph();
    let landing = landing(&base);
    let visible = instances(&base);
    let mut runtime = Runtime::new(
        base,
        WorldPos::new(landing, Vec3Mm::new(start_mm, 0, 0)),
        SENSITIVITY_DEG_PER_PX,
        89.0,
    )
    .with_fixed_step_ns(step_ns)
    .with_position_interpolation(tween);
    let mut backend = MouseBackend::new();
    let (mut stepped_prev, mut shown_prev) = (start_mm, start_mm);
    let (mut stepped_jump, mut shown_min, mut shown_max) = (0i64, i64::MAX, 0i64);
    // Steady state only: the first two frames run before the first step lands.
    for frame in 0..120u32 {
        let outcome = runtime
            .run_frame_with_dt(
                &mut backend,
                &visible,
                [0.0, 0.0, 0.0, 1.0],
                frame_ns,
                |camera, step| {
                    let metres = (STEP_MM as f64 * step.dt_ns as f64 / 1e6).round() as i64;
                    camera.local_mm = Vec3Mm::new(camera.local_mm.x + metres.max(1), 0, 0);
                },
            )
            .expect("frame");
        let stepped = runtime.camera().local_mm.x;
        let shown = outcome.render_camera.local_mm.x;
        stepped_jump = stepped_jump.max((stepped - stepped_prev).abs());
        if frame >= 2 {
            let moved = (shown - shown_prev).abs();
            shown_min = shown_min.min(moved);
            shown_max = shown_max.max(moved);
        }
        stepped_prev = stepped;
        shown_prev = shown;
    }
    (stepped_jump, shown_min, shown_max, stepped_prev - start_mm)
}

/// Did the loop actually hold the rate it was paced at?
///
/// When it does not, the fixed-step accumulator starts running more than one step
/// per frame: `sim` grows, `end to end` grows by whole steps, and the table stops
/// describing the rate printed in its own header. The only trace of that used to
/// be the `wall` line *below* the table, which is easy to read past. So ask the
/// question explicitly and answer it above the table.
fn rate_miss(frames: u64, hz: u64, wall: Duration) -> Option<(f64, f64, f64)> {
    let budget = 1e9 / hz as f64;
    let actual = wall.as_secs_f64() * 1e9 / frames as f64;
    (actual > budget * 1.02).then_some((1e9 / actual, actual, budget))
}

#[allow(clippy::too_many_arguments)]
fn run(
    label: &str,
    when: SampleWhen,
    frames: u64,
    sim_ns: u64,
    hz: u64,
    step_hz: u64,
    smooth: Option<f32>,
    tween: bool,
) -> Summary {
    let frame_ns = 1_000_000_000 / hz;
    let base = graph();
    let landing = landing(&base);
    let visible = instances(&base);
    let start_mm = 10_000;
    let mut runtime = Runtime::new(
        base,
        WorldPos::new(landing, Vec3Mm::new(start_mm, 0, 0)),
        SENSITIVITY_DEG_PER_PX,
        89.0,
    )
    .with_fixed_step_ns(1_000_000_000 / step_hz)
    .with_position_interpolation(tween);
    if let Some(alpha) = smooth {
        runtime = runtime.with_smoothing(alpha);
    }
    let mut backend = MouseBackend::new();
    let per_frame_px = VELOCITY_PX_PER_MS * (frame_ns as f32 / 1e6);
    // Per step, so the sim does the same work per simulated second at any pacing.
    let sim_step_ns = sim_ns;
    let reports = 8u64;

    let start = Instant::now();
    let mut late = 0usize;
    let mut steps_run = 0u64;
    let mut pushed = 0u64;
    let mut applied = 0u64;
    // Mirrors the loop's accumulator: the synthetic device only claims reports
    // inside a tick that will actually run. A 0-step frame has no tick to report
    // into, and stamping the future there would be a desync by construction.
    let step_len_ns = 1_000_000_000 / step_hz;
    let mut predicted_acc_ns = 0u64;
    let mut stepped_prev_x = start_mm;
    let mut shown_prev_x = start_mm;
    let mut stepped_jump = 0i64;
    let mut shown_jump = 0i64;
    for frame in 0..frames {
        let deadline = start + Duration::from_nanos(frame * frame_ns);
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        let now = runtime.host_ns_now();
        backend.pointer = None;
        if frame % 30 == 0 {
            backend.key(frame, "Space");
            pushed += 1;
        }
        predicted_acc_ns = predicted_acc_ns.saturating_add(frame_ns);
        let mut predicted_steps = 0u64;
        while predicted_acc_ns >= step_len_ns && predicted_steps < MAX_STEPS {
            predicted_acc_ns -= step_len_ns;
            predicted_steps += 1;
        }
        predicted_acc_ns %= step_len_ns;
        let ahead_ns = if predicted_steps > 0 {
            sim_step_ns / 2
        } else {
            0
        };
        let step_px = per_frame_px / reports as f32;
        let mut late_frame = false;
        for i in 0..reports {
            let sample_ns = match when {
                // The device keeps reporting into the tick; the last report lands
                // inside it, and the loop reads it after the tick: a late latch.
                SampleWhen::AfterTick => {
                    (now + ahead_ns).saturating_sub((reports - 1 - i) * (frame_ns / reports))
                }
                // Reports stop before the tick: the freshest one is half a device
                // period old when the tick starts.
                SampleWhen::AtTickStart => now
                    .saturating_sub(DEVICE_NS / 2)
                    .saturating_sub((reports - 1 - i) * (DEVICE_NS / 8)),
            };
            if sample_ns > now {
                late_frame = true;
            }
            backend.report(PointerSample::new(sample_ns, step_px, 0.0));
        }
        if late_frame {
            late += 1;
        }
        let outcome = runtime
            .run_frame_with_dt(
                &mut backend,
                &visible,
                [0.02, 0.02, 0.03, 1.0],
                frame_ns,
                |camera, step| {
                    // The game's tick: movement, physics, animation. It owns the
                    // camera for the length of the sim stage, and its speed comes
                    // from the step length, not from the frame rate.
                    spin(sim_step_ns);
                    applied += step.events.len() as u64;
                    let metres = (STEP_MM as f64 * step.dt_ns as f64 / 1e6).round() as i64;
                    camera.local_mm = Vec3Mm::new(camera.local_mm.x + metres.max(1), 0, 0);
                },
            )
            .expect("frame");
        steps_run += u64::from(outcome.steps);
        let stepped_x = runtime.camera().local_mm.x;
        let shown_x = outcome.render_camera.local_mm.x;
        stepped_jump = stepped_jump.max((stepped_x - stepped_prev_x).abs());
        shown_jump = shown_jump.max((shown_x - shown_prev_x).abs());
        stepped_prev_x = stepped_x;
        shown_prev_x = shown_x;
    }
    let wall = start.elapsed();
    let report = runtime.report();

    if let Some((fps, per_frame, budget)) = rate_miss(frames, hz, wall) {
        println!(
            "WARNING: held {fps:.1} Hz, not {hz} Hz ({:.2} ms/frame vs {:.2} ms budget): the loop \
             was already late, so steps/frame and every stage below describe a slower loop",
            per_frame / 1e6,
            budget / 1e6
        );
    }
    print!("{}", report.render_text_with_policy(Some(runtime.policy())));
    let latch: Vec<u64> = runtime
        .traces()
        .iter()
        .map(|trace| trace.latch_age())
        .collect();
    if let Some(p) = Percentiles::from_samples(&latch) {
        println!(
            "sample age at latch: p50 {:.2} ms, p90 {:.2} ms, max {:.2} ms ({} of {frames} sampled after tick start)",
            p.p50 as f64 / 1e6,
            p.p90 as f64 / 1e6,
            p.max as f64 / 1e6,
            late
        );
    }
    let own_ns = runtime.traces().iter().fold(0u64, |acc, trace| {
        acc + trace.stage(Stage::Sim) + trace.stage(Stage::Submit)
    });
    let own_ms = own_ns as f64 / frames as f64 / 1e6
        - sim_step_ns as f64 * steps_run as f64 / frames as f64 / 1e6;
    let sim_p50 = report
        .rows
        .iter()
        .find(|row| row.stage == Stage::Sim)
        .map(|row| row.stats.p50 as f64 / 1e6)
        .unwrap_or(0.0);
    println!(
        "wall {:.0} ms ({:.2} ms/frame); {} steps ({:.2}/frame), {} dropped, alpha {:.2}; sim p50 {:.2} ms, own cost outside the tick {:.3} ms/frame",
        wall.as_secs_f64() * 1e3,
        wall.as_secs_f64() * 1e3 / frames as f64,
        steps_run,
        steps_run as f64 / frames as f64,
        runtime.dropped_steps(),
        runtime.alpha(),
        sim_p50,
        own_ms
    );
    println!(
        "camera x: largest jump per frame {stepped_jump} mm stepped, {shown_jump} mm shown (tween {})",
        if tween { "on" } else { "off" }
    );
    let drive = runtime.drive();
    let lag_ms =
        (drive.yaw_target_deg() - drive.yaw_deg()) / SENSITIVITY_DEG_PER_PX / VELOCITY_PX_PER_MS;
    println!(
        "aim: target {:.2} deg, shown {:.2} deg, tracking lag {:.1} ms",
        drive.yaw_target_deg(),
        drive.yaw_deg(),
        lag_ms
    );
    println!(
        "events: {pushed} key presses pushed, {applied} applied (a multi-step frame must not replay them)"
    );
    println!("--- {label} ---\n");

    Summary {
        distance_mm: runtime.camera().local_mm.x - start_mm,
        yaw_deg: drive.yaw_deg(),
        steps: steps_run,
    }
}
