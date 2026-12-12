//! Turning rendering off must change only whether a frame is drawn.
//!
//! Two arms, same scripted walk, same fixed step, explicit frame delta so the
//! result does not depend on wall-clock jitter: one draws every frame, one stops
//! drawing for a while and then resumes. Tick count, walked distance and the
//! pixels of the resumed frame have to match exactly.

use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_swrast::Swrast;
use trit_view_adapter::InstanceSpec;

const FRAME_NS: u64 = 1_000_000_000 / 120;
const STEP_HZ: u64 = 60;
const WALK_MM_PER_STEP: i64 = 50;
const CLEAR: [f32; 4] = [0.10, 0.12, 0.16, 1.0];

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
    (0..4u64)
        .map(|i| InstanceSpec {
            id: i + 1,
            asset: 100 + i,
            position: WorldPos::new(
                landing,
                Vec3Mm::new(3_000 + i as i64 * 2_500, 0, 9_000 + i as i64 * 2_000),
            ),
            prev_position: None,
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: None,
            flags: 0,
        })
        .collect()
}

struct Arm {
    drawn: u64,
    skipped: u64,
    ticks: u64,
    walked_mm: i64,
    hash: u64,
    pixels: Vec<u8>,
}

/// `off` is the half-open frame range `[from, to)` that runs without rendering.
fn run(frames: u64, off: (u64, u64)) -> Arm {
    let graph = game_graph();
    let landing = landing(&graph);
    let mut runtime = Runtime::new(graph, WorldPos::new(landing, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(STEP_HZ as f64);
    let mut backend = Swrast::new(160, 90);
    let blocks = blocks(landing);

    for frame in 0..frames {
        let camera = runtime.camera().local_mm;
        backend.set_world_anchor([
            camera.x as f32 / 1000.0,
            camera.y as f32 / 1000.0,
            camera.z as f32 / 1000.0,
        ]);
        let draw = frame < off.0 || frame >= off.1;
        runtime.set_render_enabled(draw);
        let rendered = runtime
            .frame_with_dt(&mut backend, &blocks, CLEAR, FRAME_NS, |camera, _| {
                camera.local_mm.x += WALK_MM_PER_STEP
            })
            .expect("frame");
        assert_eq!(rendered.is_some(), draw, "frame {frame}");
    }
    assert_eq!(backend.frames(), runtime.rendered_frames());

    Arm {
        drawn: runtime.rendered_frames(),
        skipped: runtime.skipped_frames(),
        ticks: runtime.tick_count(),
        walked_mm: runtime.camera().local_mm.x,
        hash: backend.last_hash(),
        pixels: backend.pixels().to_vec(),
    }
}

#[test]
fn a_render_gap_keeps_the_logic_and_the_pixels() {
    let frames = 40;
    let gap = (10, 25);
    let always = run(frames, (frames, frames));
    let gapped = run(frames, gap);
    let never = run(frames, (0, frames));

    assert_eq!(always.drawn, frames);
    assert_eq!(gapped.drawn, frames - (gap.1 - gap.0));
    assert_eq!(gapped.skipped, gap.1 - gap.0);
    assert_eq!(never.drawn, 0);
    assert_eq!(never.skipped, frames);

    // Logic does not care about drawing.
    assert_eq!(gapped.ticks, always.ticks);
    assert_eq!(never.ticks, always.ticks);
    assert_eq!(gapped.walked_mm, always.walked_mm);
    assert_eq!(never.walked_mm, always.walked_mm);

    // The first frame after the gap is the same frame the never-stopped arm drew.
    assert_eq!(gapped.hash, always.hash);
    assert_eq!(gapped.pixels, always.pixels);

    // A skipped frame leaves no trace, so latency percentiles are not diluted.
    assert!(gapped.ticks > 0, "the walk actually ran");
}
