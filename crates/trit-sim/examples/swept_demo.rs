//! Body-vs-body swept response: does a fast mover get through another mover?
//!
//! Two lanes close head-on at 1 800 mm per 120 Hz step — the geometry where an
//! end-of-step overlap check sees nothing, because every pair swaps sides between
//! two ticks. The same bodies are then stepped with the sweep off, which is the
//! M1.58 behaviour, to put a number on what the sweep is worth.

use std::time::Instant;

use trit_sim::Sim;
use trit_spatial::Aabb;

const STEP_120: u64 = 8_333_333;

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// Pairs live 4 m apart in x and 1 m apart in y, so each pair is its own
/// experiment: the only body in reach is its counterpart.
fn lane(count: i64, left: bool) -> Vec<Aabb> {
    (0..count)
        .map(|index| {
            let x = if left {
                index * 4_000
            } else {
                index * 4_000 + 1_000
            };
            Aabb::cube([x, index * 1_000, 0], 150)
        })
        .collect()
}

struct Run {
    crossed: usize,
    overlapping: usize,
    clamped: u64,
    micros_per_frame: f64,
    frames: u64,
}

fn run(swept: bool, half: i64, ticks: u64) -> Run {
    let mut sim = Sim::new(4_000).with_swept(swept);
    let mut ids = 0u64;
    for body in lane(half, true) {
        sim.space_mut(1).add_body(ids, body, [216_000, 0, 0]);
        ids += 1;
    }
    for body in lane(half, false) {
        sim.space_mut(1).add_body(ids, body, [-216_000, 0, 0]);
        ids += 1;
    }

    let started = Instant::now();
    let mut clamped = 0;
    for _ in 0..ticks {
        clamped += sim.step(STEP_120).clamped;
    }
    let elapsed = started.elapsed();

    let space = sim.space(1).expect("space");
    let bodies: Vec<Aabb> = space.movers().iter().map(|mover| mover.body()).collect();
    // Lanes are ordered, so a crossing is a left body that ended right of a right one.
    let lefts = &bodies[..half as usize];
    let rights = &bodies[half as usize..];
    let crossed = lefts
        .iter()
        .zip(rights.iter())
        .filter(|(left, right)| left.center()[0] > right.center()[0])
        .count();
    let mut overlapping = 0;
    for (index, a) in bodies.iter().enumerate() {
        for b in &bodies[index + 1..] {
            if a.overlaps(b) {
                overlapping += 1;
            }
        }
    }
    Run {
        crossed,
        overlapping,
        clamped,
        micros_per_frame: elapsed.as_secs_f64() * 1e6 / ticks as f64,
        frames: ticks,
    }
}

/// A queue that compresses behind a parked leader: one sweep pass stops one link,
/// so this is what the pass budget buys.
fn queue(half: i64, ticks: u64, passes: u8) -> (usize, i64, u64) {
    let mut sim = Sim::new(4_000).with_sweep_passes(passes);
    sim.space_mut(2)
        .add_body(0, Aabb::cube([60_000, 500, 0], 150), [0, 0, 0]);
    for index in 1..=half {
        // Every follower is slower than the one behind it, so each pair closes.
        let speed = (half + 1 - index) * 8_000;
        sim.space_mut(2).add_body(
            index as u64,
            Aabb::cube([60_000 - index * 1_000, 500, 0], 150),
            [speed, 0, 0],
        );
    }
    let mut clamped = 0;
    for _ in 0..ticks {
        clamped += sim.step(STEP_120).clamped;
    }
    let space = sim.space(2).expect("space");
    let leader = space.mover(0).expect("leader").body();
    let passed = space
        .movers()
        .iter()
        .skip(1)
        .filter(|mover| mover.body().min[0] > leader.center()[0])
        .count();
    let bodies: Vec<Aabb> = space.movers().iter().map(|mover| mover.body()).collect();
    let mut min_gap = i64::MAX;
    for (index, body) in bodies.iter().enumerate().skip(1) {
        // Walk backwards down the queue: each body against the one in front.
        let front = bodies[..index]
            .iter()
            .filter(|front| front.min[0] > body.min[0])
            .min_by_key(|front| (front.min[0] - body.min[0]).abs());
        if let Some(front) = front {
            min_gap = min_gap.min(front.min[0] - body.max[0]);
        }
    }
    (passed, min_gap, clamped)
}

fn main() {
    let half = env_u64("TRIT_SWEPT_N", 200) as i64;
    let ticks = env_u64("TRIT_SWEPT_TICKS", 5);

    for swept in [false, true] {
        let run = run(swept, half, ticks);
        let bodies = (2 * half) as f64;
        println!(
            "swept={swept:<5} bodies={} ticks={} crossed={} overlapping={} clamped={} \
             {:.0} us/frame {:.0} ns/body/frame",
            bodies,
            run.frames,
            run.crossed,
            run.overlapping,
            run.clamped,
            run.micros_per_frame,
            run.micros_per_frame * 1e3 / bodies,
        );
    }

    // One pass stops one link, so the chain length the default budget covers is
    // the thing to measure, not a number picked to look good.
    for (half, passes) in [(8, 3u8), (32, 3), (32, 32)] {
        let (passed, min_gap, clamped) = queue(half, 20, passes);
        println!(
            "queue: {half} followers, {passes} sweep passes -> passed_leader={passed} \
             min_gap={min_gap} mm clamped={clamped}"
        );
    }
}
