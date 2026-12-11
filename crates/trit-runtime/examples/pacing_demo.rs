//! How late a 120 Hz loop wakes up, by pacing policy.
//!
//! ```text
//! cargo run --release -p trit-runtime --example pacing_demo
//! TRIT_PACING_FRAMES=1200 cargo run --release -p trit-runtime --example pacing_demo
//! ```
//!
//! No simulation, no rendering: this measures the wait itself, because that is the
//! part every other stage inherits. A frame cannot be handed to the backend before
//! the loop wakes up, so `late` here is added to the age of the pixels one for one.
//!
//! The interesting number is not the average — it is the tail. `sleep` guarantees a
//! minimum wait and promises nothing about the maximum, and the frames that wake
//! 2 ms late are the ones a player feels.

use std::time::Instant;

use trit_latency::Percentiles;
use trit_runtime::{Pacer, Pacing};

const PERIOD_NS: u64 = 1_000_000_000 / 120;

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

struct Arm {
    policy: Pacing,
    /// Wake time as an offset from the pacer's origin.
    at: Vec<u64>,
    /// Signed error of the wake itself.
    wake: Vec<i64>,
    overrun: Vec<u64>,
    spun_total: u64,
    wall: u64,
}

fn run(policy: Pacing, frames: u64) -> Arm {
    let mut pacer = Pacer::with_pacing(PERIOD_NS, policy);
    let mut arm = Arm {
        policy,
        at: Vec::with_capacity(frames as usize),
        wake: Vec::with_capacity(frames as usize),
        overrun: Vec::with_capacity(frames as usize),
        spun_total: 0,
        wall: 0,
    };
    let start = Instant::now();
    for _ in 0..frames {
        let report = pacer.wait();
        arm.at.push(start.elapsed().as_nanos() as u64);
        arm.wake.push(report.wake_ns);
        arm.overrun.push(report.overrun_ns);
        arm.spun_total += report.spun_ns;
    }
    arm.wall = start.elapsed().as_nanos() as u64;
    arm
}

fn us(ns: f64) -> f64 {
    ns / 1e3
}

fn main() {
    let frames = env_u64("TRIT_PACING_FRAMES", 300);
    let arms = [
        Pacing::Sleep,
        Pacing::Hybrid { spin_ns: 100_000 },
        Pacing::Hybrid { spin_ns: 300_000 },
        Pacing::Hybrid { spin_ns: 1_000_000 },
    ];
    let runs: Vec<Arm> = arms.iter().map(|policy| run(*policy, frames)).collect();

    println!(
        "{frames} frames at 120 Hz (period {:.3} ms), wait only, no work between deadlines",
        PERIOD_NS as f64 / 1e6
    );
    // Print the compiled-in default, not the constant: the point of a per-platform
    // window is that this line differs between the Linux and Windows runs of the
    // very same source.
    match Pacing::DEFAULT {
        Pacing::Hybrid { spin_ns } => println!(
            "platform default: hybrid spin {} µs ({})",
            spin_ns / 1_000,
            std::env::consts::OS
        ),
        other => println!("platform default: {:?} ({})", other, std::env::consts::OS),
    }
    println!(
        "{:<22} {:>9} {:>9} {:>9} {:>9} {:>11} {:>9}",
        "policy", "late p50", "late p90", "late p99", "late max", "spin total", "wall"
    );
    for arm in &runs {
        let late: Vec<u64> = arm
            .wake
            .iter()
            .map(|value| (*value).max(0) as u64)
            .collect();
        let p = Percentiles::from_samples(&late).expect("frames");
        let spin_pct = arm.spun_total as f64 / arm.wall as f64 * 100.0;
        println!(
            "{:<22} {:>7.1}us {:>7.1}us {:>7.1}us {:>7.1}us {:>8.2}% {:>7.1}ms",
            match arm.policy {
                Pacing::Hybrid { spin_ns } => format!("hybrid spin {}us", spin_ns / 1_000),
                Pacing::Sleep => "sleep".to_string(),
                Pacing::Spin => "spin".to_string(),
                Pacing::Free => "free".to_string(),
            },
            us(p.p50 as f64),
            us(p.p90 as f64),
            us(p.p99 as f64),
            us(p.max as f64),
            spin_pct,
            arm.wall as f64 / 1e6
        );
    }

    // Frame interval spread: what the display would actually see.
    println!();
    println!(
        "{:<22} {:>12} {:>12} {:>12}",
        "policy", "interval p50", "interval p99", "p99-p50"
    );
    for arm in &runs {
        let intervals: Vec<u64> = arm
            .at
            .windows(2)
            .map(|pair| pair[1].saturating_sub(pair[0]))
            .collect();
        let p = Percentiles::from_samples(&intervals).expect("frames");
        println!(
            "{:<22} {:>9.1}us {:>9.1}us {:>9.1}us",
            match arm.policy {
                Pacing::Hybrid { spin_ns } => format!("hybrid spin {}us", spin_ns / 1_000),
                Pacing::Sleep => "sleep".to_string(),
                Pacing::Spin => "spin".to_string(),
                Pacing::Free => "free".to_string(),
            },
            us(p.p50 as f64),
            us(p.p99 as f64),
            us((p.p99 as f64 - p.p50 as f64).abs())
        );
    }
    println!();
    println!(
        "the spin totals are CPU burned on purpose; on a 2 vCPU box that is CPU the render thread does not get"
    );
}
