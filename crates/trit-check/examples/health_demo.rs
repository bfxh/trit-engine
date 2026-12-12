//! Scene health checks on the real loop: 240 frames of the walk with nothing
//! wrong, then one injected defect per case.
//!
//! ```text
//! cargo run --release -p trit-check --example health_demo
//! ```
//!
//! The clean pass is the one that matters for regression: if a future change makes
//! a cube sink a millimetre or drops the eye under its near plane, this run stops
//! saying `clean`. The defect pass is the other half — a check that never fires is
//! indistinguishable from no check at all, so each defect is injected on purpose
//! and asserted.

use std::time::Instant;

use trit_check::{check, Body, Camera, CheckConfig, Kind, Point};
use trit_kernel::prelude::*;
use trit_latency::Percentiles;
use trit_runtime::Runtime;
use trit_view_adapter::{HashBackend, InstanceSpec};

const FRAME_NS: u64 = 1_000_000_000 / 120;
const STEP_HZ: u64 = 60;
const WALK_MM_PER_STEP: i64 = 50;
const EYE_MM: i64 = 4_000;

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
            // The older demos place 11 cubes at 6 distinct coordinates: five pairs
            // sit exactly on top of each other, which nobody noticed because they
            // only ever measured frame time. The checker found it on its first run
            // (5 interpenetrations per frame, worst 2400 mm), so this demo spreads
            // the second ring instead of reproducing the bug.
            let ring = i / 6;
            let (x, z) = (x, z + ring as i64 * 12_000);
            let asset = 100 + i;
            let half_m = half_m(asset);
            InstanceSpec {
                id: i + 1,
                asset,
                // World y = half extent puts the bottom face exactly on the
                // ground; the checker reads the same number the renderer does.
                position: WorldPos::new(
                    landing,
                    Vec3Mm::new(x, (half_m * 1000.0).round() as i64, z),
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

/// The reference rasterizer's size rule, kept in one place per crate that needs it.
fn half_m(asset: u64) -> f32 {
    0.5 + (asset % 3) as f32 * 0.35
}

fn bodies(blocks: &[InstanceSpec], space: u64) -> Vec<Body> {
    blocks
        .iter()
        .map(|spec| {
            Body::new(
                spec.id,
                space,
                Point::new(
                    spec.position.local_mm.x,
                    spec.position.local_mm.y,
                    spec.position.local_mm.z,
                ),
                (half_m(spec.asset) * 1000.0).round() as i64,
            )
        })
        .collect()
}

fn main() {
    let config = CheckConfig::default();
    let frames = 240u64;
    let (graph, landing, blocks) = scenario();
    let space = landing.get();
    let mut runtime = Runtime::new(graph, WorldPos::new(landing, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(STEP_HZ as f64)
        .with_position_interpolation(true);
    let mut backend = HashBackend::default();

    // Clean pass: the loop as it really runs, checked every frame.
    let mut health = trit_check::Health::default();
    let mut cost_ns = Vec::with_capacity(frames as usize);
    let start = Instant::now();
    for frame in 0..frames {
        runtime
            .run_frame_with_dt(
                &mut backend,
                &blocks,
                [0.10, 0.12, 0.16, 1.0],
                FRAME_NS,
                |c, _| c.local_mm.x += WALK_MM_PER_STEP,
            )
            .expect("frame");
        let camera = Camera {
            space,
            eye_mm: Point::new(
                runtime.camera().local_mm.x,
                runtime.camera().local_mm.y + EYE_MM,
                runtime.camera().local_mm.z,
            ),
        };
        let before = Instant::now();
        let report = check(&bodies(&blocks, space), Some(&camera), &config);
        cost_ns.push(before.elapsed().as_nanos() as u64);
        if !report.is_clean() {
            println!("frame {frame}: {}", report.summary());
        }
        health.observe(&report);
    }
    let wall = start.elapsed();
    let p50 = Percentiles::from_samples(&cost_ns).expect("samples").p50;
    let p90 = Percentiles::from_samples(&cost_ns).expect("samples").p90;
    println!(
        "{frames} frames in {:.2} s (walking {WALK_MM_PER_STEP} mm/step): {} bodies, {} pair tests, \
         {} cross-space skipped",
        wall.as_secs_f64(),
        blocks.len(),
        health.pairs(),
        health.cross_space_pairs()
    );
    println!(
        "check cost p50 {:.1} us  p90 {:.1} us per frame",
        p50 as f64 / 1e3,
        p90 as f64 / 1e3
    );
    println!("clean pass: {}", health.summary());
    assert!(health.is_clean(), "clean scene reported findings");

    // Defect pass: one injected problem per case, asserted.
    println!("\ninjected defects (one frame each):");
    let clean = bodies(&blocks, space);
    let eye = Camera {
        space,
        eye_mm: Point::new(0, EYE_MM, 0),
    };

    let mut sunk = clean.clone();
    sunk[2].center_mm.y -= 250;
    expect(&sunk, &eye, Kind::Sunk, 250);

    // Two 1 m cubes, 120 mm off-centre on x: 880 mm of overlap remains on x,
    // which is the cheapest axis to separate them along, so that is the depth —
    // not the 1 m they share on y and z.
    let mut stacked = clean.clone();
    stacked[8].center_mm = Point::new(
        stacked[2].center_mm.x + 120,
        stacked[2].center_mm.y,
        stacked[2].center_mm.z,
    );
    expect(&stacked, &eye, Kind::Interpenetration, 880);

    // 3 m in one tick with a 500 mm half extent: faster than its own width per
    // tick, so an unswept move could pass through a wall.
    let mut tunneled = clean.clone();
    tunneled[5].prev_center_mm = Some(Point::new(
        tunneled[5].center_mm.x - 3_000,
        tunneled[5].center_mm.y,
        tunneled[5].center_mm.z,
    ));
    expect(&tunneled, &eye, Kind::Tunneling, 3_000);

    // Same 3 m move, but with a 40 mm knife wall halfway along it: neither end of
    // the tick overlaps the wall, so only the swept volume can see the crossing.
    let mut through = clean.clone();
    let mover = through[5];
    let prev = Point::new(
        mover.center_mm.x - 3_000,
        mover.center_mm.y,
        mover.center_mm.z,
    );
    through[5].prev_center_mm = Some(prev);
    through.push(Body::new(
        999,
        space,
        Point::new(prev.x + 1_500, 20, mover.center_mm.z),
        20,
    ));
    let report = check(&through, Some(&eye), &CheckConfig::default());
    let crossing = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::PassThrough)
        .unwrap_or_else(|| panic!("pass-through not detected: {}", report.summary()));
    assert_eq!((crossing.id, crossing.other), (6, Some(999)));
    // 1500 mm to the wall centre, less 500 mm of body and 20 mm of wall = 980.
    assert!(
        (975..=985).contains(&crossing.amount_mm),
        "{}",
        crossing.amount_mm
    );
    println!(
        "  {:<16} {:>5} mm  id 6 (with id 999)  [{}]",
        Kind::PassThrough.name(),
        crossing.amount_mm,
        crossing.severity
    );

    // 8 m in one tick: tunneling *and* a teleport.
    let mut teleported = clean.clone();
    teleported[6].prev_center_mm = Some(Point::new(
        teleported[6].center_mm.x - 8_000,
        teleported[6].center_mm.y,
        teleported[6].center_mm.z,
    ));
    expect(&teleported, &eye, Kind::Teleport, 8_000);

    // Eye 150 mm above the ground, 300 mm needed.
    let low = Camera {
        space,
        eye_mm: Point::new(0, 150, 0),
    };
    expect(&clean, &low, Kind::CameraLow, 150);

    println!("\nevery check fired at least once; the clean pass stayed clean");
}

fn expect(bodies: &[Body], camera: &Camera, kind: Kind, amount_mm: i64) {
    let report = check(bodies, Some(camera), &CheckConfig::default());
    let finding = report
        .findings()
        .iter()
        .find(|f| f.kind == kind)
        .unwrap_or_else(|| panic!("{kind:?} not detected: {}", report.summary()));
    assert_eq!(
        finding.amount_mm,
        amount_mm,
        "{kind:?} depth wrong: {}",
        report.summary()
    );
    let pair = match finding.other {
        Some(other) => format!(" (with id {other})"),
        None => String::new(),
    };
    println!(
        "  {:<16} {:>5} mm  id {}{}  [{}]",
        kind.name(),
        finding.amount_mm,
        finding.id,
        pair,
        finding.severity
    );
}
