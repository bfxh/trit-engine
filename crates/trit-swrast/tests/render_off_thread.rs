//! The one path M1.54 left unverified: `RenderThread` as the backend when
//! rendering is off.
//!
//! M1.54 said "rendering off = no submit; the render thread has nothing to do".
//! That was only tested with a synchronous `HashBackend`. Here the backend is a
//! real worker thread: the assertion is that twenty logic-only frames hand it
//! zero jobs, and that the loop still runs its ticks.

use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_swrast::RenderThread;

fn graph() -> (FrameGraph, FrameId) {
    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let planet = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");
    (frames, planet)
}

#[test]
fn rendering_off_never_hands_a_frame_to_the_render_thread() {
    let (frames, frame) = graph();
    let mut runtime = Runtime::new(frames, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_rendering(false);
    let step_ns = runtime.step_ns().expect("fixed step");

    let mut thread = RenderThread::spawn(trit_swrast::Swrast::new(64, 36));
    for _ in 0..20 {
        let outcome = runtime
            .advance_with_dt(&mut thread, step_ns, |_pose, _step| {})
            .expect("advance");
        assert_eq!(outcome.steps, 1);
    }

    assert_eq!(runtime.skipped_frames(), 20);
    assert_eq!(runtime.rendered_frames(), 0);
    assert_eq!(runtime.tick_count(), 20);
    assert_eq!(thread.stats().rendered, 0, "worker got nothing to do");
    assert_eq!(thread.stats().errors, 0);
    assert_eq!(thread.pending(), 0);
    assert!(thread.try_take().is_none());
    thread.shutdown();
}

#[test]
fn rendering_on_hands_frames_over_again() {
    let (frames, frame) = graph();
    let mut runtime = Runtime::new(frames, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0);
    let step_ns = runtime.step_ns().expect("fixed step");

    let mut thread = RenderThread::spawn(trit_swrast::Swrast::new(64, 36));
    // One logic-only frame first, then two real ones: the switch itself must not
    // depend on the backend having been idle.
    runtime.set_render_enabled(false);
    runtime
        .advance_with_dt(&mut thread, step_ns, |_pose, _step| {})
        .expect("advance");
    runtime.set_render_enabled(true);

    for _ in 0..2 {
        runtime
            .run_frame_with_dt(&mut thread, &[], [0.0, 0.0, 0.0, 1.0], step_ns, |_, _| {})
            .expect("frame");
    }
    thread.shutdown();

    assert_eq!(runtime.rendered_frames(), 2);
    assert_eq!(runtime.skipped_frames(), 1);
    // The loop submitted two; the worker may replace a pending job with the next
    // one, so the accounting is rendered + dropped, not rendered alone.
    assert_eq!(thread.stats().rendered + thread.stats().dropped, 2);
}
