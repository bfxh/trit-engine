//! One loop, four states: what each state costs and what it refuses.
//!
//! The numbers this prints are the whole argument for the state layer:
//!
//! - `paused` frames must leave the tick counter alone and must not submit;
//! - `headless` frames must keep the tick counter moving with zero submits;
//! - resuming must not restore a stale world (ticks continue, not restart);
//! - a shut-down loop must refuse the next frame instead of quietly idling.
//!
//! Run: `cargo run --release -p trit-runtime --example state_demo`

use std::time::Instant;

use trit_kernel::prelude::*;
use trit_runtime::{GameState, Runtime};
use trit_view_adapter::{HashBackend, InstanceSpec};

const FRAME_NS: u64 = 1_000_000_000 / 120;
const CLEAR: [f32; 4] = [0.10, 0.12, 0.16, 1.0];
/// Distance the scripted camera walks per tick, so a frozen world is visible in
/// the camera position, not only in a bool.
const WALK_MM_PER_TICK: i64 = 25;

fn graph() -> (FrameGraph, FrameId) {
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
    (frames, world)
}

fn main() {
    let (frames, frame) = graph();
    let mut rt = Runtime::new(frames, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0);
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];

    println!("TRIT state machine · 120 Hz step, frame delta 8 333 333 ns, empty scene");
    println!();
    println!("state     frames  ticks   drawn  skipped    us/frame  world after the phase");

    let mut phase = |rt: &mut Runtime, state: GameState, frames: u32| {
        if rt.state() != state {
            rt.set_state(state).expect("legal transition");
        }
        let (ticks0, drawn0, skipped0, x0) = (
            rt.tick_count(),
            rt.rendered_frames(),
            rt.skipped_frames(),
            rt.camera().local_mm.x,
        );
        let at = Instant::now();
        for _ in 0..frames {
            let drawn = rt
                .frame_with_dt(&mut backend, none, CLEAR, FRAME_NS, |pose, _step| {
                    pose.local_mm = Vec3Mm::new(
                        pose.local_mm.x + WALK_MM_PER_TICK,
                        pose.local_mm.y,
                        pose.local_mm.z,
                    );
                })
                .expect("frame")
                .is_some();
            assert_eq!(drawn, state.presents(), "{state:?} drawn={drawn}");
        }
        let us = at.elapsed().as_nanos() as f64 / 1000.0 / f64::from(frames);
        let walked = rt.camera().local_mm.x - x0;
        println!(
            "{:<9} {:>6} {:>6} {:>6} {:>8} {:>11.3}  walked {walked} mm",
            state.name(),
            frames,
            rt.tick_count() - ticks0,
            rt.rendered_frames() - drawn0,
            rt.skipped_frames() - skipped0,
            us
        );
    };

    phase(&mut rt, GameState::Running, 40);
    phase(&mut rt, GameState::Paused, 30);
    // Pausing is not a back door into headless: those are different promises.
    let refused = rt
        .set_state(GameState::Headless)
        .expect_err("paused -> headless must be refused");
    println!("\nrefused while paused: {refused}");
    // Resume, then take the two hops the table does allow.
    phase(&mut rt, GameState::Running, 1);
    phase(&mut rt, GameState::Headless, 60);
    phase(&mut rt, GameState::Running, 20);

    println!();
    println!(
        "totals: ticks {} · drawn {} · logic-only {} · dropped steps {} · camera x {} mm",
        rt.tick_count(),
        rt.rendered_frames(),
        rt.skipped_frames(),
        rt.dropped_steps(),
        rt.camera().local_mm.x
    );

    rt.set_state(GameState::Shutdown).expect("shutdown");
    let err = rt
        .frame_with_dt(&mut backend, none, CLEAR, FRAME_NS, |_, _| {})
        .expect_err("shutdown must refuse frames");
    println!("after shutdown: {err}");

    assert_eq!(rt.tick_count(), 40 + 1 + 60 + 20);
    assert_eq!(rt.rendered_frames(), 40 + 1 + 20);
    assert_eq!(rt.skipped_frames(), 30 + 60);
    assert_eq!(rt.dropped_steps(), 0);
}
