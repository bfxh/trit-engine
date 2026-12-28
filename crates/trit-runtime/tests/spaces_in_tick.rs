//! Multiple spaces in one tick: the same local numbers must not cross.
//!
//! `Sim` owns one static grid per space, so a body in space 1 cannot be stopped
//! by space 0's wall even though both use identical coordinates. That is the
//! property M1.53's `World` assumes; this test is where the two meet.

use trit_check::{Body, CheckConfig, Health, Point, Scene, World};
use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_sim::Sim;
use trit_spatial::Aabb;
use trit_view_adapter::HashBackend;

const HALF: i64 = 75;
const WALL_HALF: i64 = 250;
const LANE: i64 = 1_000;
const SPEED_MM_PER_S: i64 = 216_000;
const STRIDE: i64 = 100_000;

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

fn reach(movers: usize) -> i64 {
    LANE * movers as i64 / 2 + LANE
}

/// One wall of touching 500 mm cubes at x = 3 000.
fn walls(movers: usize) -> Vec<Aabb> {
    let span = reach(movers);
    (0..(2 * span / 500))
        .map(|i| {
            let z = -span + i * 500;
            Aabb::new([3_000, 0, z], [3_500, 2_000, z + 500])
        })
        .collect()
}

/// Lanes offset by 250 mm so each mover sits inside one cube, not on a seam.
fn starts(movers: usize) -> Vec<Aabb> {
    let span = reach(movers);
    (0..movers)
        .map(|i| Aabb::cube([0, HALF, -span + i as i64 * LANE + 250], HALF))
        .collect()
}

fn body_of(id: u64, now: &Aabb, prev: &Aabb) -> Body {
    let c = now.center();
    let p = prev.center();
    Body::new(id, 0, Point::new(c[0], c[1], c[2]), HALF).moved_from(Point::new(p[0], p[1], p[2]))
}

struct Run {
    sim: Sim,
    health: Vec<Health>,
    cross_pairs: u64,
    hops: u64,
    clean: bool,
}

/// Spaces `0..spaces` have a wall; `spaces` is the naive control; `spaces + 1` is
/// empty (same local start, nothing in the way).
fn run(spaces: usize, movers: usize, ticks: u64) -> Run {
    let (graph, frame) = world();
    let mut runtime = Runtime::new(graph, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0)
        .with_fixed_step_hz(120.0)
        .with_rendering(false);
    let step_ns = runtime.step_ns().expect("fixed step");
    let mut backend = HashBackend::default();

    let walls = walls(movers);
    let starts = starts(movers);
    let mut sim = Sim::new(2_000);
    for space in 0..=spaces as u64 {
        let s = sim.space_mut(space);
        for wall in &walls {
            s.add_static(*wall);
        }
        for (i, start) in starts.iter().enumerate() {
            s.add_body(i as u64, *start, [SPEED_MM_PER_S, 0, 0]);
        }
    }
    // The empty space: same local bodies, written straight into the grid-less
    // space by giving it no statics.
    let empty = spaces as u64 + 1;
    for (i, start) in starts.iter().enumerate() {
        sim.space_mut(empty)
            .add_body(i as u64, *start, [SPEED_MM_PER_S, 0, 0]);
    }

    let mut naive: Vec<Aabb> = starts.clone();
    let mut naive_prev = naive.clone();

    let config = CheckConfig {
        tunnel_widths: 64,
        max_findings: 1_000_000,
        ..CheckConfig::default()
    };
    let mut check_world = World::new(config);
    for space in 0..=(spaces as u64 + 1) {
        check_world.add(Scene::new(space, Point::new(space as i64 * STRIDE, 0, 0)));
    }

    let mut health = vec![Health::default(); spaces + 2];
    let mut last = None;
    for _ in 0..ticks {
        runtime
            .advance_with_dt(&mut backend, step_ns, |_pose, _step| {
                sim.step(step_ns);
                for (now, prev) in naive.iter_mut().zip(naive_prev.iter()) {
                    *now = prev.translated([1_800, 0, 0]);
                }
            })
            .expect("advance");

        for space in sim.spaces() {
            let mut bodies: Vec<Body> = space
                .statics()
                .iter()
                .enumerate()
                .map(|(i, wall)| {
                    let c = wall.aabb().center();
                    Body::new(
                        space.space() * 1_000_000 + 900_000 + i as u64,
                        0,
                        Point::new(c[0], WALL_HALF, c[2]),
                        WALL_HALF,
                    )
                })
                .collect();
            bodies.extend(space.movers().iter().map(|mover| {
                body_of(
                    space.space() * 1_000_000 + mover.id(),
                    &mover.body(),
                    &mover.prev(),
                )
            }));
            let scene = check_world.scene_mut(space.space()).expect("scene");
            scene.set_bodies(bodies);
        }

        let control = spaces as u64;
        let mut bodies: Vec<Body> = walls
            .iter()
            .enumerate()
            .map(|(i, wall)| {
                let c = wall.center();
                Body::new(
                    control * 1_000_000 + 900_000 + i as u64,
                    0,
                    Point::new(c[0], WALL_HALF, c[2]),
                    WALL_HALF,
                )
            })
            .collect();
        bodies.extend(
            naive
                .iter()
                .zip(naive_prev.iter())
                .enumerate()
                .map(|(i, (now, prev))| body_of(control * 1_000_000 + i as u64, now, prev)),
        );
        let scene = check_world.scene_mut(control).expect("control scene");
        scene.set_bodies(bodies);
        naive_prev.clone_from(&naive);

        let report = check_world.check();
        for (space, health) in health.iter_mut().enumerate() {
            if let Some(scene_report) = report.scene(space as u64) {
                health.observe(scene_report);
            }
        }
        last = Some(report);
    }

    let report = last.expect("ticks > 0");
    Run {
        sim,
        health,
        cross_pairs: report.cross_pairs(),
        hops: report.hops(),
        clean: report.is_clean(),
    }
}

#[test]
fn every_space_stops_at_its_own_wall() {
    let run = run(4, 32, 5);
    for space in 0..4u64 {
        let sim_space = run.sim.space(space).expect("space");
        assert_eq!(
            sim_space.rebuilds(),
            1,
            "statics did not change, no rebuild"
        );
        for mover in sim_space.movers() {
            // The wall takes the millimetres and then the velocity (M1.60), so by
            // the last tick a stopped body asks for nothing and `was_blocked` is
            // false: the position is what proves it was stopped.
            assert_eq!(mover.body().max[0], 3_000 - 1, "1 mm skin");
            assert_eq!(mover.velocity(), [0, 0, 0], "the wall ate the velocity");
            assert!(!mover.was_blocked(), "nothing left to ask for");
            assert_eq!(mover.last().pushed_mm, 0);
        }
        let health = &run.health[space as usize];
        assert_eq!(health.frames(), 5);
        assert!(health.is_clean(), "space {space}: {}", health.summary());
    }
}

#[test]
fn the_same_numbers_in_an_empty_space_are_not_blocked() {
    let run = run(4, 32, 5);
    let empty = run.sim.space(5).expect("empty space");
    for mover in empty.movers() {
        assert!(!mover.was_blocked(), "nothing to hit in the empty space");
        assert_eq!(mover.body().center()[0], 5 * 1_800);
    }
}

#[test]
fn the_naive_control_is_still_caught_and_the_world_is_otherwise_clean() {
    let run = run(4, 32, 5);
    let control = &run.health[4];
    assert_eq!(control.count(trit_check::Kind::PassThrough), 32);
    assert_eq!(run.cross_pairs, 0);
    assert_eq!(run.hops, 0);
    assert!(run.clean, "unexpected cross-scene finding");
}

#[test]
fn the_same_ticks_give_the_same_positions_twice() {
    let a = run(3, 16, 6);
    let b = run(3, 16, 6);
    for space in 0..5u64 {
        let sa = a.sim.space(space).expect("space");
        let sb = b.sim.space(space).expect("space");
        assert_eq!(
            sa.movers()
                .iter()
                .map(|m| m.body().center())
                .collect::<Vec<_>>(),
            sb.movers()
                .iter()
                .map(|m| m.body().center())
                .collect::<Vec<_>>()
        );
    }
}
