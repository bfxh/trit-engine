//! Eight spaces, one tick, one checker.
//!
//! ```text
//! cargo run --release -p trit-runtime --example spaces_demo
//! TRIT_SPACES=16 TRIT_SPACE_MOVERS=200 TRIT_SPACE_TICKS=60 cargo run --release -p trit-runtime --example spaces_demo
//! ```
//!
//! The layer under test is [`trit_spatial::Sim`]: it owns the body table, keeps
//! one static grid per space, and steps every space independently. A body in
//! space 3 must never be stopped by space 5's wall, even when both spaces use the
//! same local numbers — which is exactly what M1.53's `Scene`/`World` exists to
//! keep honest.
//!
//! So the run is: runtime ticks → `Sim::step` → each space's bodies handed to
//! `trit_check::World` as a `Scene` with its own origin → one `WorldReport`. A
//! ninth space is moved naively, as a control: the checker must still find its
//! pass-throughs, or the zero in the other eight means nothing.

use std::time::Instant;

use trit_check::{Body, Camera, CheckConfig, Health, Point, Scene, World};
use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_sim::Sim;
use trit_spatial::Aabb;
use trit_view_adapter::HashBackend;

const HALF: i64 = 75;
const WALL_HALF: i64 = 250;
const LANE: i64 = 1_000;
/// 216 m/s at 120 Hz = 1 800 mm per tick.
const SPEED_MM_PER_S: i64 = 216_000;
/// How far apart two spaces' local origins sit, so a cross-space comparison
/// would be visibly wrong if it ever happened.
const SPACE_STRIDE_MM: i64 = 100_000;

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn world() -> (FrameGraph, FrameId) {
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

struct Layout {
    statics: Vec<Aabb>,
    starts: Vec<Aabb>,
}

/// One 500 mm wall per space, `movers` lanes behind it.
///
/// The walkable collider is a slab, but a check `Body` is a cube; so the wall is
/// built as touching 500 mm cubes and each one is also a check body. Same
/// geometry in both places, no translation layer to get wrong.
fn layout(movers: usize) -> Layout {
    let reach = LANE * movers as i64 / 2 + LANE;
    let cubes = (2 * reach / 500) as usize;
    let statics: Vec<Aabb> = (0..cubes)
        .map(|i| {
            let z = -reach + i as i64 * 500;
            Aabb::new([3_000, 0, z], [3_500, 2_000, z + 500])
        })
        .collect();
    let starts = (0..movers)
        // +250 in z: each mover sits inside one 500 mm cube instead of on a seam,
        // so a naive step crosses exactly one wall body, not two.
        .map(|i| {
            Aabb::cube(
                [0, HALF, i as i64 * LANE - LANE * movers as i64 / 2 + 250],
                HALF,
            )
        })
        .collect();
    Layout { statics, starts }
}

/// Body id space: one block per scene, so no two scenes reuse an id (the world
/// check counts duplicate ids across the whole world).
fn body_id(space: u64, slot: u64) -> u64 {
    space * 1_000_000 + slot
}

fn body_of(id: u64, now: &Aabb, prev: &Aabb) -> Body {
    let c = now.center();
    let p = prev.center();
    Body::new(id, 0, Point::new(c[0], c[1], c[2]), HALF).moved_from(Point::new(p[0], p[1], p[2]))
}

fn main() {
    let spaces = env_u64("TRIT_SPACES", 8) as usize;
    let movers = env_u64("TRIT_SPACE_MOVERS", 60) as usize;
    let ticks = env_u64("TRIT_SPACE_TICKS", 5);

    let (graph, frame) = world();
    let mut runtime = Runtime::new(graph, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_rendering(false);
    let step_ns = runtime.step_ns().expect("fixed step");
    let mut backend = HashBackend::default();

    let layout = layout(movers);
    let mut sim = Sim::new(2_000);
    for space in 0..spaces as u64 {
        let sim_space = sim.space_mut(space);
        for wall in &layout.statics {
            sim_space.add_static(*wall);
        }
        for (i, start) in layout.starts.iter().enumerate() {
            sim_space.add_body(i as u64, *start, [SPEED_MM_PER_S, 0, 0]);
        }
    }

    // The control: same geometry, no response, never enters `Sim`.
    let mut naive: Vec<Aabb> = layout.starts.clone();
    let mut naive_prev = naive.clone();

    let mut check_world = World::new(CheckConfig {
        tunnel_widths: 64,
        max_findings: 1_000_000,
        ..CheckConfig::default()
    });
    for space in 0..spaces as u64 {
        check_world.add(Scene::new(
            space,
            Point::new(space as i64 * SPACE_STRIDE_MM, 0, 0),
        ));
    }
    check_world.add(Scene::new(
        spaces as u64,
        Point::new(spaces as i64 * SPACE_STRIDE_MM, 0, 0),
    ));

    let mut health: Vec<Health> = vec![Health::default(); spaces + 1];
    let mut last_report = None;
    let mut step_ns_total = 0u128;
    let mut ticks_run = 0u64;
    for _ in 0..ticks {
        let started = Instant::now();
        runtime
            .advance_with_dt(&mut backend, step_ns, |_pose, _step| {
                sim.step(step_ns);
                for (now, prev) in naive.iter_mut().zip(naive_prev.iter()) {
                    *now = prev.translated([1_800, 0, 0]);
                }
            })
            .expect("advance");
        step_ns_total += started.elapsed().as_nanos();
        ticks_run += 1;

        for space in 0..sim.spaces().len() {
            let sim_space = &sim.spaces()[space];
            let mut bodies: Vec<Body> = sim_space
                .statics()
                .iter()
                .enumerate()
                .map(|(i, wall)| {
                    let c = wall.aabb().center();
                    // The collider is a slab; the check body is a cube, so it sits
                    // at the bottom of the slab, where the movers are.
                    Body::new(
                        body_id(sim_space.space(), 900_000 + i as u64),
                        0,
                        Point::new(c[0], WALL_HALF, c[2]),
                        WALL_HALF,
                    )
                })
                .collect();
            bodies.extend(sim_space.movers().iter().map(|mover| {
                body_of(
                    body_id(sim_space.space(), mover.id()),
                    &mover.body(),
                    &mover.prev(),
                )
            }));
            let scene = check_world
                .scene_mut(sim_space.space())
                .expect("scene was added");
            scene.set_bodies(bodies);
            scene.camera = Some(Camera {
                space: sim_space.space(),
                eye_mm: Point::new(0, 1_700, 0),
            });
        }

        let mut control = Vec::with_capacity(naive.len());
        for (i, wall) in layout.statics.iter().enumerate() {
            let c = wall.center();
            control.push(Body::new(
                body_id(spaces as u64, 900_000 + i as u64),
                0,
                Point::new(c[0], WALL_HALF, c[2]),
                WALL_HALF,
            ));
        }
        control.extend(
            naive
                .iter()
                .zip(naive_prev.iter())
                .enumerate()
                .map(|(i, (now, prev))| body_of(body_id(spaces as u64, i as u64), now, prev)),
        );
        let scene = check_world.scene_mut(spaces as u64).expect("control scene");
        scene.set_bodies(control);
        naive_prev.clone_from(&naive);

        // A per-frame report only describes the last tick; the crossing that
        // matters may be three ticks back. Fold every frame into a `Health`.
        let report = check_world.check();
        for (space, health) in health.iter_mut().enumerate() {
            if let Some(scene_report) = report.scene(space as u64) {
                health.observe(scene_report);
            }
        }
        last_report = Some(report);
    }

    let report = last_report.expect("at least one tick");
    println!(
        "{spaces} spaces x {movers} movers + one 500 mm wall each, {ticks} ticks at 120 Hz, rendering off"
    );
    println!("space  blocked  pass-through  interpenetration  parked max x");
    for space in 0..spaces as u64 {
        let sim_space = sim.space(space).expect("space");
        let r = &health[space as usize];
        let parked = sim_space
            .movers()
            .iter()
            .map(|mover| mover.body().max[0])
            .max()
            .unwrap_or(0);
        println!(
            "{space:<6} {:>7}  {:>12}  {:>16}  {parked:>14}",
            sim_space
                .movers()
                .iter()
                .filter(|m| m.was_blocked())
                .count(),
            r.count(trit_check::Kind::PassThrough),
            r.count(trit_check::Kind::Interpenetration),
        );
    }
    let control = &health[spaces];
    println!(
        "control (naive, no response): pass-through {}, interpenetration {}",
        control.count(trit_check::Kind::PassThrough),
        control.count(trit_check::Kind::Interpenetration)
    );
    println!(
        "grid rebuilds per space: {}..={} (ticks {}, so one rebuild per space)",
        sim.spaces().iter().map(|s| s.rebuilds()).min().unwrap_or(0),
        sim.spaces().iter().map(|s| s.rebuilds()).max().unwrap_or(0),
        ticks_run
    );
    println!(
        "step cost: {:.0} ns/body/tick, {:.1} µs/frame for {} bodies",
        step_ns_total as f64 / (spaces as f64 * movers as f64 * ticks_run.max(1) as f64),
        step_ns_total as f64 / 1_000.0 / ticks_run.max(1) as f64,
        spaces * movers
    );
    println!(
        "world report: cross-space pairs {}, hops {}, dirty scenes {}",
        report.cross_pairs(),
        report.hops(),
        report.dirty_scenes()
    );
    println!("{}", report.summary());
}
