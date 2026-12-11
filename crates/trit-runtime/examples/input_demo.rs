//! Input as a layer of its own: three arms, same loop, different sources.
//!
//! Run with `cargo run --release -p trit-runtime --example input_demo`.
//!
//! What this shows:
//!   * a 1 kHz device folded into 120 Hz frames turns exactly as far as its
//!     folded total says (480 display points -> 10.56 degrees with 0.022 deg/px);
//!   * a frame with no input still ticks — logic does not depend on input;
//!   * events land on the first fixed step of the frame and are not replayed,
//!     even when a frame runs more than one step.

use trit_input::{InputFrame, InputSource, QueueInput};
use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_view_adapter::{HashBackend, InputEvent, InputKind, InstanceSpec};

const FRAMES: u64 = 120;
const FRAME_NS: u64 = 1_000_000_000 / 120;
const STEP_NS: u64 = 1_000_000_000 / 120;
const REPORTS_PER_FRAME: u64 = 8;
const PX_PER_REPORT: f32 = 0.5;
const DEG_PER_PX: f32 = 0.022;
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn runtime() -> Runtime {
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
    Runtime::new(frames, WorldPos::new(world, Vec3Mm::ZERO), DEG_PER_PX, 89.0)
        .with_fixed_step_hz(120.0)
}

fn key(id: u64) -> InputEvent {
    InputEvent {
        frame_id: id,
        kind: InputKind::Key,
        hit: None,
        text: None,
    }
}

struct Arm {
    name: &'static str,
    ticks: u64,
    steps: u32,
    events: usize,
    yaw_deg: f32,
    folded: u64,
}

fn run_pointer() -> Arm {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    let mut queue = QueueInput::new();
    let mut steps = 0u32;
    let mut ticks = 0u64;
    let mut events = 0usize;

    for _ in 0..FRAMES {
        let t = rt.host_ns_now();
        for _ in 0..REPORTS_PER_FRAME {
            queue.push_pointer(t, PX_PER_REPORT, 0.0);
        }
        let input = queue.poll(t);
        let outcome = rt
            .frame_with_input_dt(&mut backend, input, none, CLEAR, FRAME_NS, |_, step| {
                events += step.events.len();
            })
            .expect("frame")
            .expect("drawn");
        assert!(outcome.sample.is_some(), "every frame carried a pointer");
        steps += outcome.steps;
        ticks += 1;
    }

    Arm {
        name: "queue 1 kHz pointer",
        ticks,
        steps,
        events,
        yaw_deg: rt.drive().pose().yaw_deg,
        folded: queue.folded(),
    }
}

fn run_silent() -> Arm {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    let mut steps = 0u32;
    let mut ticks = 0u64;
    let mut events = 0usize;

    for _ in 0..FRAMES {
        let outcome = rt
            .frame_with_input_dt(
                &mut backend,
                InputFrame::none(),
                none,
                CLEAR,
                FRAME_NS,
                |_, step| events += step.events.len(),
            )
            .expect("frame")
            .expect("drawn");
        assert!(outcome.sample.is_none());
        steps += outcome.steps;
        ticks += 1;
    }

    Arm {
        name: "nothing supplied",
        ticks,
        steps,
        events,
        yaw_deg: rt.drive().pose().yaw_deg,
        folded: 0,
    }
}

fn run_events() -> Arm {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    let mut queue = QueueInput::new();
    let mut steps = 0u32;
    let mut ticks = 0u64;
    let mut events = 0usize;

    // A frame that is two steps wide: the events must not be applied twice.
    let wide = 2 * STEP_NS;
    for f in 0..FRAMES {
        let t = rt.host_ns_now();
        queue.push_event(t, key(2 * f));
        queue.push_event(t, key(2 * f + 1));
        let input = queue.poll(t);
        let outcome = rt
            .frame_with_input_dt(&mut backend, input, none, CLEAR, wide, |_, step| {
                events += step.events.len();
            })
            .expect("frame")
            .expect("drawn");
        steps += outcome.steps;
        ticks += 1;
    }

    Arm {
        name: "2 keys/frame, 2 steps",
        ticks,
        steps,
        events,
        yaw_deg: rt.drive().pose().yaw_deg,
        folded: 0,
    }
}

fn main() {
    println!(
        "input_demo: {FRAMES} frames @120 Hz, fixed step 120 Hz, \
         {REPORTS_PER_FRAME} reports/frame of {PX_PER_REPORT} px"
    );
    println!(
        "{:<22} {:>6} {:>6} {:>7} {:>10} {:>8}",
        "arm", "ticks", "steps", "events", "yaw_deg", "reports"
    );
    for arm in [run_pointer(), run_silent(), run_events()] {
        println!(
            "{:<22} {:>6} {:>6} {:>7} {:>10.4} {:>8}",
            arm.name, arm.ticks, arm.steps, arm.events, arm.yaw_deg, arm.folded
        );
    }
    let expected = FRAMES as f32 * REPORTS_PER_FRAME as f32 * PX_PER_REPORT * DEG_PER_PX;
    println!(
        "folded total {:.0} px -> {:.4} deg expected, {:.4} deg measured",
        FRAMES as f32 * REPORTS_PER_FRAME as f32 * PX_PER_REPORT,
        expected,
        run_pointer().yaw_deg
    );
}
