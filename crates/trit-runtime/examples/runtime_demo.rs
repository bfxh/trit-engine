//! Drives the real frame loop and reports what it costs.
//!
//! ```text
//! cargo run -p trit-runtime --example runtime_demo
//! TRIT_RUNTIME_FRAMES=600 TRIT_RUNTIME_SMOOTH=0.5 cargo run -p trit-runtime --example runtime_demo
//! ```
//!
//! Not a model: the loop is paced to 120 Hz for real (busy-wait to the frame
//! deadline), the game tick inside each frame really burns its time, and the
//! pointer is a 1 kHz device whose report lands inside the tick. Two sampling
//! orders run side by side — polling *after* the tick (late latch) and polling at
//! tick start — because the difference between them is the whole argument for the
//! loop's ordering.

use std::time::{Duration, Instant};

use trit_kernel::prelude::*;
use trit_latency::{Percentiles, Stage};
use trit_runtime::{coalesce_pointer, Runtime};
use trit_view_adapter::{
    FrameOutput, HashBackend, InstanceSpec, PointerSample, SceneFrame, ViewBackend, ViewError,
};

const FRAME_NS: u64 = 8_333_333;
const SENSITIVITY_DEG_PER_PX: f32 = 0.022;
/// 0.25 px/ms = 250 px/s of slow tracking, a normal strafe-aim speed.
const VELOCITY_PX_PER_MS: f32 = 0.25;
/// Pointer report period: 1 kHz, the common gaming-mouse setting.
const DEVICE_NS: u64 = 1_000_000;

/// Pointer channel on top of the hashing backend: submission stays the same, the
/// device just reports a new sample every frame.
struct MouseBackend {
    inner: HashBackend,
    /// The fold of every report since the last frame: what the loop consumes.
    pointer: Option<PointerSample>,
}

impl MouseBackend {
    fn new() -> Self {
        Self {
            inner: HashBackend::default(),
            pointer: None,
        }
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

fn main() {
    let frames = env_u64("TRIT_RUNTIME_FRAMES", 240);
    let sim_ns = env_u64("TRIT_RUNTIME_SIM_MS", 2) * 1_000_000;
    let compare = env_u64("TRIT_RUNTIME_COMPARE", 1) != 0;
    let smoothing = std::env::var("TRIT_RUNTIME_SMOOTH")
        .ok()
        .and_then(|value| value.parse::<f32>().ok());

    println!(
        "{frames} frames at 120 Hz, {:.1} ms tick, 1 kHz pointer, 8 instances",
        sim_ns as f64 / 1e6
    );
    run(
        "poll after tick (late latch)",
        SampleWhen::AfterTick,
        frames,
        sim_ns,
        None,
    );
    if compare {
        run(
            "poll at tick start (stale)",
            SampleWhen::AtTickStart,
            frames,
            sim_ns,
            None,
        );
    }
    if let Some(alpha) = smoothing {
        run(
            &format!("late latch + smoothing alpha={alpha}"),
            SampleWhen::AfterTick,
            frames,
            sim_ns,
            Some(alpha),
        );
    }
}

fn run(label: &str, when: SampleWhen, frames: u64, sim_ns: u64, smooth: Option<f32>) {
    let base = graph();
    let landing = landing(&base);
    let visible = instances(&base);
    let mut runtime = Runtime::new(
        base,
        WorldPos::new(landing, Vec3Mm::new(10_000, 0, 0)),
        SENSITIVITY_DEG_PER_PX,
        89.0,
    );
    if let Some(alpha) = smooth {
        runtime = runtime.with_smoothing(alpha);
    }
    let mut backend = MouseBackend::new();
    let per_frame_px = VELOCITY_PX_PER_MS * (FRAME_NS as f32 / 1e6);

    let start = Instant::now();
    let mut late = 0usize;
    for frame in 0..frames {
        let deadline = start + Duration::from_nanos(frame * FRAME_NS);
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        let now = runtime.host_ns_now();
        // Eight reports per frame at 1 kHz. Same total motion either way; only
        // where the last report lands differs.
        backend.pointer = None;
        let reports = 8u64;
        let step_px = per_frame_px / reports as f32;
        let mut late_frame = false;
        for i in 0..reports {
            let sample_ns = match when {
                // The device keeps reporting into the tick; the last report lands
                // 1 ms after the frame started, and the loop reads it after the
                // tick: a late latch.
                SampleWhen::AfterTick => {
                    (now + sim_ns / 2).saturating_sub((reports - 1 - i) * (FRAME_NS / reports))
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
        runtime
            .run_frame_with(&mut backend, &visible, [0.02, 0.02, 0.03, 1.0], |camera| {
                // The game's tick: movement, physics, animation. It owns the
                // camera for the length of the sim stage.
                spin(sim_ns);
                camera.local_mm = Vec3Mm::new(camera.local_mm.x + 3, 0, 0);
            })
            .expect("frame");
    }
    let wall = start.elapsed();
    let report = runtime.report();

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
    let own_ms = own_ns as f64 / frames as f64 / 1e6 - sim_ns as f64 / 1e6;
    let sim_p50 = report
        .rows
        .iter()
        .find(|row| row.stage == Stage::Sim)
        .map(|row| row.stats.p50 as f64 / 1e6)
        .unwrap_or(0.0);
    println!(
        "wall {:.0} ms ({:.2} ms/frame); sim p50 {:.2} ms, our own cost outside the tick {:.3} ms/frame",
        wall.as_secs_f64() * 1e3,
        wall.as_secs_f64() * 1e3 / frames as f64,
        sim_p50,
        own_ms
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
    println!("--- {label} ---\n");
}
