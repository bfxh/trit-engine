//! The tick, with collision response, verified by the checker.
//!
//! ```text
//! cargo run --release -p trit-runtime --example collision_demo
//! TRIT_COL_MOVERS=1000 TRIT_COL_FRAMES=60 cargo run --release -p trit-runtime --example collision_demo
//! ```
//!
//! Two worlds are driven by the same [`Runtime`] at a 120 Hz fixed step, with
//! rendering off: the only per-step work is the movement delta.
//!
//! - **naive**: `pos += delta` — what an engine does before it has a response.
//! - **slide**: [`Slider::slide`], buffer reused across bodies and frames.
//!
//! After each tick both worlds are handed to [`trit_check::check`] as bodies with
//! their previous centre attached, and [`Health`] folds the frame in. The wall is
//! a body too, so a mover that ends up behind it is a **pass-through finding**,
//! not something the overlap test could see: at both ends of the tick the mover
//! and the wall touch nothing.
//!
//! `tunnel_widths` is raised on purpose: the default treats any move wider than
//! two body widths as a warning, which is right when nothing sweeps, but here the
//! step is 1.8 m by design and the response sweeps it. Pass-through is the proof;
//! tunneling is only the pre-filter that assumes no response exists.

use std::time::Instant;

use trit_check::{check, Body, CheckConfig, Health, Kind, Point};
use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_sim::Slider;
use trit_spatial::{Aabb, Grid};
use trit_view_adapter::HashBackend;

/// Half extent of a mover: 150 mm cube.
const HALF: i64 = 75;
/// Half extent of a wall cube: 500 mm.
const WALL_HALF: i64 = 250;
/// 216 m/s at a 120 Hz step = 1 800 mm per tick.
const SPEED_MM_PER_S: i64 = 216_000;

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

/// One lane per mover: a 500 mm wall cube straight ahead in +x.
struct Scene {
    /// Static obstacles, the things a mover may not enter.
    walls: Vec<Aabb>,
    /// Grid over `walls`, rebuilt once — walls never move.
    grid: Grid,
    /// Start box of every mover.
    starts: Vec<Aabb>,
}

impl Scene {
    /// Walls in a line along z, one per lane, plus movers an equal distance apart.
    fn straight(movers: usize) -> Self {
        let lane = 1_000i64;
        let walls: Vec<Aabb> = (0..movers)
            .map(|i| {
                let z = i as i64 * lane;
                Aabb::new(
                    [3_000, 0, z - WALL_HALF],
                    [3_000 + 2 * WALL_HALF, 2 * WALL_HALF, z + WALL_HALF],
                )
            })
            .collect();
        let starts = (0..movers)
            .map(|i| Aabb::cube([0, HALF, i as i64 * lane], HALF))
            .collect();
        let mut grid = Grid::new(2_000);
        for wall in &walls {
            grid.insert(*wall);
        }
        Self {
            walls,
            grid,
            starts,
        }
    }

    /// An 80 m wall of touching cubes, and movers lined up behind it.
    ///
    /// Longer than the movers can travel in z, so no one slips around the end
    /// while sliding: the only way out is through.
    fn along(movers: usize) -> Self {
        let wall_start = -20_000i64;
        let cubes = 160;
        let walls: Vec<Aabb> = (0..cubes)
            .map(|i| {
                let z = wall_start + i as i64 * 500;
                Aabb::new(
                    [3_000, 0, z - WALL_HALF],
                    [3_000 + 2 * WALL_HALF, 2 * WALL_HALF, z + WALL_HALF],
                )
            })
            .collect();
        let starts = (0..movers)
            .map(|i| Aabb::cube([0, HALF, wall_start + i as i64 * 200], HALF))
            .collect();
        let mut grid = Grid::new(2_000);
        for wall in &walls {
            grid.insert(*wall);
        }
        Self {
            walls,
            grid,
            starts,
        }
    }

    fn wall_bodies(&self) -> Vec<Body> {
        self.walls
            .iter()
            .enumerate()
            .map(|(i, wall)| {
                let c = wall.center();
                Body::new(i as u64, 0, Point::new(c[0], c[1], c[2]), WALL_HALF)
            })
            .collect()
    }
}

/// What one arm did over its whole run.
struct Arm {
    /// Final centre of every mover.
    end: Vec<Aabb>,
    /// Findings folded over every tick.
    health: Health,
    /// Time spent inside the step closure, response only.
    response_ns: u128,
    /// Ticks the runtime actually ran.
    ticks: u64,
}

/// Drive `frames` ticks of the real loop, moving every body by `delta` each tick.
fn run(scene: &Scene, frames: u64, delta: [i64; 3], slide: bool) -> Arm {
    let (graph, frame) = world();
    let mut runtime = Runtime::new(graph, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_rendering(false);
    let step_ns = runtime.step_ns().expect("fixed step");

    let mut backend = HashBackend::default();
    let mut slider = Slider::new();
    let mut now = scene.starts.clone();
    let mut prev = scene.starts.clone();
    let wall_bodies = scene.wall_bodies();
    let config = CheckConfig {
        tunnel_widths: 64,
        max_findings: 1_000_000,
        ..CheckConfig::default()
    };
    let mut health = Health::default();
    let mut response_ns = 0u128;

    for _ in 0..frames {
        let mut spent = 0u128;
        runtime
            .advance_with_dt(&mut backend, step_ns, |_pose, _step| {
                let started = Instant::now();
                for (slot, from) in now.iter_mut().zip(prev.iter()) {
                    *slot = if slide {
                        slider.slide(&scene.grid, *from, delta, 4).to
                    } else {
                        from.translated(delta)
                    };
                }
                spent += started.elapsed().as_nanos();
            })
            .expect("advance");
        response_ns += spent;

        let mut bodies = wall_bodies.clone();
        bodies.extend(
            now.iter()
                .zip(prev.iter())
                .enumerate()
                .map(|(i, (to, from))| {
                    let c = to.center();
                    let p = from.center();
                    Body::new(i as u64 + 10_000, 0, Point::new(c[0], c[1], c[2]), HALF)
                        .moved_from(Point::new(p[0], p[1], p[2]))
                }),
        );
        health.observe(&check(&bodies, None, &config));
        prev.clone_from(&now);
    }

    Arm {
        end: now,
        health,
        response_ns,
        ticks: runtime.tick_count(),
    }
}

fn main() {
    let movers = env_u64("TRIT_COL_MOVERS", 300) as usize;
    let frames = env_u64("TRIT_COL_FRAMES", 6);
    // 1800 mm per 120 Hz tick, expressed through the same integer path the demo
    // uses for its frame delta: 216 000 mm/s over 8 333 333 ns.
    let step_mm = SPEED_MM_PER_S * 8_333_333 / 1_000_000_000;
    let delta = [step_mm, 0, 0];

    println!("120 Hz fixed step, rendering off, {step_mm} mm per tick");

    let scene = Scene::straight(movers);
    let naive = run(&scene, frames, delta, false);
    let slid = run(&scene, frames, delta, true);
    let wall_face = 3_000;
    let wall_back = 3_000 + 2 * WALL_HALF;
    let naive_past = naive
        .end
        .iter()
        .filter(|body| body.center()[0] > wall_back + HALF)
        .count();
    let slid_stop = slid.end.iter().map(|b| b.center()[0]).max().unwrap_or(0);
    let naive_stop = naive.end.iter().map(|b| b.center()[0]).max().unwrap_or(0);

    println!();
    println!("A. {movers} movers straight into a 500 mm wall, {frames} ticks:");
    println!(
        "  naive : x ends at {naive_stop} ({naive_past}/{movers} behind the wall), pass-through {} (worst {} mm), interpenetration {}",
        naive.health.count(Kind::PassThrough),
        naive.health.worst(Kind::PassThrough),
        naive.health.count(Kind::Interpenetration)
    );
    println!(
        "  slide : x ends at {slid_stop} (face {wall_face}, 1 mm skin), pass-through {}, interpenetration {}",
        slid.health.count(Kind::PassThrough),
        slid.health.count(Kind::Interpenetration)
    );
    println!(
        "  ticks {} vs {}, response {:.0} ns/body-tick",
        naive.ticks,
        slid.ticks,
        slid.response_ns as f64 / (movers as f64 * slid.ticks.max(1) as f64)
    );

    let bodies = env_u64("TRIT_COL_ALONG", 200) as usize;
    let frames = env_u64("TRIT_COL_ALONG_FRAMES", 60);
    let delta = [700, 0, 500];
    let scene = Scene::along(bodies);
    let naive = run(&scene, frames, delta, false);
    let slid = run(&scene, frames, delta, true);
    let z = |arm: &Arm| arm.end[0].center()[2] - scene.starts[0].center()[2];
    let z_ask = frames as i64 * 500;
    let x = |arm: &Arm| arm.end.iter().map(|b| b.center()[0]).max().unwrap_or(0);

    println!();
    println!("B. {bodies} movers pushing [700, 0, 500] along an 80 m wall for {frames} ticks:");
    println!(
        "  naive : pass-through {}, interpenetration {}, x ends at {}, z travelled {} of {z_ask}",
        naive.health.count(Kind::PassThrough),
        naive.health.count(Kind::Interpenetration),
        x(&naive),
        z(&naive)
    );
    println!(
        "  slide : pass-through {}, interpenetration {}, x ends at {}, z travelled {} of {z_ask}",
        slid.health.count(Kind::PassThrough),
        slid.health.count(Kind::Interpenetration),
        x(&slid),
        z(&slid)
    );
    println!(
        "  response {:.0} ns/body-tick, {:.1} µs/frame for {bodies} bodies",
        slid.response_ns as f64 / (bodies as f64 * slid.ticks.max(1) as f64),
        slid.response_ns as f64 / 1_000.0 / slid.ticks.max(1) as f64
    );
    println!();
    println!("A clean run is `pass-through 0, interpenetration 0`; the naive arm is what the checker exists to catch.");
}
