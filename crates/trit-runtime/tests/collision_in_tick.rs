//! The checker's pass-through finding, before and after the tick has a response.
//!
//! This is the closure the whole spatial stack was built for: the same bodies,
//! the same step, the same `check()` call — only the movement changes.
//!
//! - naive `pos += delta`: the checker reports one pass-through per mover, and
//!   the final overlap test reports nothing, because every mover is *behind* the
//!   wall and touching nothing.
//! - `Slider::slide` inside the runtime's step: pass-through 0, interpenetration
//!   0, and every mover parked 1 mm in front of the wall with its other axis
//!   untouched.

use trit_check::{check, Body, CheckConfig, Health, Kind, Point};
use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_sim::Slider;
use trit_spatial::{Aabb, Grid};
use trit_view_adapter::HashBackend;

const HALF: i64 = 75;
const WALL_HALF: i64 = 250;
const WALL_FACE: i64 = 3_000;
/// 216 m/s over one 120 Hz step: 1 800 mm per tick, deliberately far more than
/// the 500 mm wall is thick.
const SPEED_MM_PER_S: i64 = 216_000;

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

struct Scene {
    wall_bodies: Vec<Body>,
    grid: Grid,
    starts: Vec<Aabb>,
}

impl Scene {
    /// One 500 mm cube per mover, straight ahead, movers 1 m apart.
    fn straight(movers: usize) -> Self {
        let walls: Vec<Aabb> = (0..movers)
            .map(|i| {
                let z = i as i64 * 1_000;
                Aabb::new(
                    [WALL_FACE, 0, z - WALL_HALF],
                    [WALL_FACE + 2 * WALL_HALF, 2 * WALL_HALF, z + WALL_HALF],
                )
            })
            .collect();
        let starts = (0..movers)
            .map(|i| Aabb::cube([0, HALF, i as i64 * 1_000], HALF))
            .collect();
        Self::new(walls, starts)
    }

    /// A long wall of touching cubes; every mover slides along it.
    fn along(movers: usize) -> Self {
        let start_z = -20_000i64;
        // Long enough that no mover reaches the end while sliding in z.
        let cubes = 200i64;
        let walls: Vec<Aabb> = (0..cubes)
            .map(|i| {
                let z = start_z + i * 500;
                Aabb::new(
                    [WALL_FACE, 0, z - WALL_HALF],
                    [WALL_FACE + 2 * WALL_HALF, 2 * WALL_HALF, z + WALL_HALF],
                )
            })
            .collect();
        let starts = (0..movers)
            .map(|i| Aabb::cube([0, HALF, start_z + i as i64 * 200], HALF))
            .collect();
        Self::new(walls, starts)
    }

    fn new(walls: Vec<Aabb>, starts: Vec<Aabb>) -> Self {
        let wall_bodies = walls
            .iter()
            .enumerate()
            .map(|(i, wall)| {
                let c = wall.center();
                Body::new(i as u64, 0, Point::new(c[0], c[1], c[2]), WALL_HALF)
            })
            .collect();
        let mut grid = Grid::new(2_000);
        for wall in &walls {
            grid.insert(*wall);
        }
        Self {
            wall_bodies,
            grid,
            starts,
        }
    }
}

struct Run {
    end: Vec<Aabb>,
    health: Health,
    ticks: u64,
}

fn run(scene: &Scene, frames: u64, delta: [i64; 3], slide: bool) -> Run {
    let (graph, frame) = world();
    let mut runtime = Runtime::new(graph, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_rendering(false);
    let step_ns = runtime.step_ns().expect("fixed step");
    let mut backend = HashBackend::default();
    let mut slider = Slider::new();
    let mut now = scene.starts.clone();
    let mut prev = scene.starts.clone();
    let config = CheckConfig {
        // The step is 1.8 m on purpose and the response sweeps it; the default
        // pre-filter would warn about every body every tick.
        tunnel_widths: 64,
        max_findings: 1_000_000,
        ..CheckConfig::default()
    };
    let mut health = Health::default();

    for _ in 0..frames {
        let outcome = runtime
            .advance_with_dt(&mut backend, step_ns, |_pose, _step| {
                for (slot, from) in now.iter_mut().zip(prev.iter()) {
                    *slot = if slide {
                        slider.slide(&scene.grid, *from, delta, 4).to
                    } else {
                        from.translated(delta)
                    };
                }
            })
            .expect("advance");
        assert_eq!(outcome.steps, 1, "one fixed step per 120 Hz frame");

        let mut bodies = scene.wall_bodies.clone();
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

    Run {
        end: now,
        health,
        ticks: runtime.tick_count(),
    }
}

fn step_mm() -> i64 {
    SPEED_MM_PER_S * 8_333_333 / 1_000_000_000
}

#[test]
fn the_naive_tick_passes_through_and_the_checker_is_the_only_thing_that_sees_it() {
    let movers = 64;
    let scene = Scene::straight(movers);
    let run = run(&scene, 4, [step_mm(), 0, 0], false);

    assert_eq!(run.ticks, 4);
    assert_eq!(run.health.count(Kind::PassThrough), movers as u64);
    // Every mover is past the far face of its wall...
    assert!(run
        .end
        .iter()
        .all(|body| body.center()[0] > WALL_FACE + 2 * WALL_HALF + HALF));
    // ...and the final frame has nothing overlapping, which is exactly why an
    // overlap-only check cannot find this.
    assert_eq!(run.health.count(Kind::Interpenetration), 0);
}

#[test]
fn the_same_tick_with_a_response_has_nothing_to_report() {
    let movers = 64;
    let scene = Scene::straight(movers);
    let delta = [step_mm(), 0, 0];
    let run = run(&scene, 4, delta, true);

    assert_eq!(run.ticks, 4);
    assert_eq!(run.health.count(Kind::PassThrough), 0);
    assert_eq!(run.health.count(Kind::Interpenetration), 0);
    // Parked exactly one skin in front of the face: box max = 3 000 - 1.
    for (body, start) in run.end.iter().zip(&scene.starts) {
        assert_eq!(body.max[0], WALL_FACE - 1, "stopped on the skin");
        assert_eq!(
            body.center()[2],
            start.center()[2],
            "no z asked, no z moved"
        );
    }
    assert_eq!(run.health.count(Kind::Tunneling), 0);
    assert!(run.health.is_clean(), "{}", run.health.summary());
}

#[test]
fn a_blocked_axis_does_not_cost_the_other_one() {
    let movers = 64;
    let scene = Scene::along(movers);
    let delta = [700, 0, 500];
    let naive = run(&scene, 40, delta, false);
    let slid = run(&scene, 40, delta, true);

    assert_eq!(slid.health.count(Kind::PassThrough), 0);
    assert_eq!(slid.health.count(Kind::Interpenetration), 0);
    assert!(naive.health.count(Kind::PassThrough) > 0);

    for (body, start) in slid.end.iter().zip(&scene.starts) {
        assert_eq!(body.max[0], WALL_FACE - 1, "x is stopped at the skin");
        assert_eq!(
            body.center()[2] - start.center()[2],
            40 * 500,
            "z is not blocked and travels the whole ask"
        );
    }
}

#[test]
fn the_same_world_and_ticks_give_the_same_positions_twice() {
    let scene = Scene::along(16);
    let a = run(&scene, 30, [700, 0, 500], true);
    let b = run(&scene, 30, [700, 0, 500], true);
    assert_eq!(
        a.end.iter().map(|x| x.center()).collect::<Vec<_>>(),
        b.end.iter().map(|x| x.center()).collect::<Vec<_>>()
    );
}
