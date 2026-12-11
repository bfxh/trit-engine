//! Momentum exchange between bodies: does a pusher push, or does it only stop?
//!
//! M1.59 stopped bodies at contact and left every velocity alone, so a body that
//! ran into a box simply stopped and the box never moved. M1.60 keeps the same
//! positional clamp (nobody overlaps) and adds one inelastic exchange along the
//! face they met through, weighted by mass.

use std::time::Instant;

use trit_sim::Sim;
use trit_spatial::Aabb;

const STEP_120: u64 = 8_333_333;
const FAST: i64 = 216_000;

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// Push one box across the floor and report where it ended up.
fn push_one(box_mass: u32, ticks: u64) -> (i64, i64, i64) {
    let mut sim = Sim::new(4_000);
    sim.space_mut(1)
        .add_body(0, Aabb::cube([0, 500, 0], 150), [FAST, 0, 0]);
    sim.space_mut(1)
        .add_body_mass(1, Aabb::cube([1_000, 500, 0], 150), [0, 0, 0], box_mass);
    for _ in 0..ticks {
        sim.step(STEP_120);
    }
    let space = sim.space(1).expect("space");
    let pusher = space.mover(0).expect("pusher");
    let boxed = space.mover(1).expect("box");
    (
        boxed.body().center()[0] - 1_000,
        boxed.velocity()[0],
        boxed.body().min[0] - pusher.body().max[0],
    )
}

/// A pusher and `boxes` boxes in a line, no walls: the whole chain has to move.
fn push_chain(boxes: u64, ticks: u64, impulses: bool) -> (i64, i64) {
    let mut sim = Sim::new(4_000).with_impulses(impulses);
    sim.space_mut(2)
        .add_body(0, Aabb::cube([0, 500, 0], 150), [FAST, 0, 0]);
    for index in 1..=boxes {
        sim.space_mut(2).add_body(
            index,
            Aabb::cube([index as i64 * 1_000, 500, 0], 150),
            [0, 0, 0],
        );
    }
    for _ in 0..ticks {
        sim.step(STEP_120);
    }
    let space = sim.space(2).expect("space");
    let tail = space.mover(boxes).expect("tail").body();
    let travel = tail.center()[0] - boxes as i64 * 1_000;
    let mut min_gap = i64::MAX;
    let bodies: Vec<Aabb> = space.movers().iter().map(|mover| mover.body()).collect();
    for pair in bodies.windows(2) {
        min_gap = min_gap.min(pair[1].min[0] - pair[0].max[0]);
    }
    (travel, min_gap)
}

/// 400 isolated pairs: cost of the exchange, not of a pile.
fn throughput(pairs: i64, ticks: u64, impulses: bool) -> f64 {
    let mut sim = Sim::new(4_000).with_impulses(impulses);
    for index in 0..pairs {
        let x = index * 4_000;
        let y = index * 1_000;
        sim.space_mut(3)
            .add_body(index as u64 * 2, Aabb::cube([x, y, 0], 150), [FAST, 0, 0]);
        sim.space_mut(3).add_body(
            index as u64 * 2 + 1,
            Aabb::cube([x + 1_000, y, 0], 150),
            [0, 0, 0],
        );
    }
    let started = Instant::now();
    for _ in 0..ticks {
        sim.step(STEP_120);
    }
    let elapsed = started.elapsed().as_secs_f64() * 1e6 / ticks as f64;
    elapsed * 1e3 / (2 * pairs) as f64
}

fn main() {
    let ticks = env_u64("TRIT_PUSH_TICKS", 30);
    let pairs = env_u64("TRIT_PUSH_PAIRS", 200) as i64;

    let (travel, speed, gap) = push_one(1, ticks);
    println!(
        "light box (m=1): travel={travel} mm speed={} mm/s gap={gap} mm",
        speed
    );
    let (travel, speed, gap) = push_one(9, ticks);
    println!(
        "heavy box (m=9): travel={travel} mm speed={} mm/s gap={gap} mm",
        speed
    );

    let (travel, gap) = push_chain(4, ticks, true);
    println!("chain of 4 (impulses on): tail_travel={travel} mm min_gap={gap} mm");
    let (travel, gap) = push_chain(4, ticks, false);
    println!("chain of 4 (impulses off): tail_travel={travel} mm min_gap={gap} mm");

    println!(
        "{pairs} pairs: impulses on {:.0} ns/body/frame, off {:.0}",
        throughput(pairs, 10, true),
        throughput(pairs, 10, false),
    );
}
