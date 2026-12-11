//! Do a priority bump and a core pin actually shrink the 120 Hz wake-up tail?
//! Measure; do not assume.
//!
//! ```text
//! cargo run --release -p trit-sched --example priority_demo
//! TRIT_SCHED_FRAMES=1200 cargo run --release -p trit-sched --example priority_demo
//! ```
//!
//! Four arms, in this order because a raised priority cannot be handed back:
//!
//! 1. `default` — whatever the process inherited;
//! 2. `pin`     — affinity only, to `TRIT_SCHED_CORE` (default 1);
//! 3. `above`   — `AboveNormal`, unpinned;
//! 4. `high`    — `High`, pinned unless `TRIT_SCHED_PIN=0`.
//!
//! Each arm prints whether the OS accepted the request. On Linux inside a
//! container raising `nice` is usually EPERM; that is a result, not an error to
//! hide — it says "this lever is unavailable here", which is why the tail stays.
//!
//! Whichever arm happens to be running when something else hits the machine is
//! the arm that looks bad, so a single table is not evidence. Run **one arm per
//! process** with `TRIT_SCHED_ARM=default|pin|above|high` and interleave
//! `default, high, high, default`: fresh processes make the trailing `default` a
//! real default again, and the reversal cancels drift.

use std::time::{Duration, Instant};

use trit_latency::Percentiles;
use trit_runtime::{Pacer, Pacing};
use trit_sched::{
    core_count, current_thread_priority, pin_current_thread, set_current_thread_priority,
    ThreadPriority,
};

const PERIOD_NS: u64 = 1_000_000_000 / 120;

fn env_arm() -> Option<String> {
    std::env::var("TRIT_SCHED_ARM")
        .ok()
        .filter(|arm| !arm.is_empty())
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_flag(key: &str, default: bool) -> bool {
    std::env::var(key).map_or(default, |value| value != "0")
}

struct Arm {
    label: &'static str,
    applied: String,
    late: Vec<u64>,
    interval: Vec<u64>,
    wall: Duration,
}

fn measure(label: &'static str, applied: String, frames: u64) -> Arm {
    let mut pacer = Pacer::with_pacing(PERIOD_NS, pacing());
    let mut late = Vec::with_capacity(frames as usize);
    let mut interval = Vec::with_capacity(frames as usize);
    let start = Instant::now();
    let mut previous = start;
    for _ in 0..frames {
        let report = pacer.wait();
        let now = Instant::now();
        late.push(report.wake_ns.max(0) as u64);
        interval.push(now.saturating_duration_since(previous).as_nanos() as u64);
        previous = now;
    }
    Arm {
        label,
        applied,
        late,
        interval,
        wall: start.elapsed(),
    }
}

fn show(arm: &Arm, frames: u64) {
    let late = Percentiles::from_samples(&arm.late).expect("samples");
    let interval = Percentiles::from_samples(&arm.interval).expect("samples");
    println!(
        "{:<16} late p50 {:>8.1} us  p90 {:>8.1} us  p99 {:>9.1} us  max {:>9.1} us | interval p99-p50 {:>7.1} us | {:.1} fps",
        arm.label,
        late.p50 as f64 / 1e3,
        late.p90 as f64 / 1e3,
        late.p99 as f64 / 1e3,
        late.max as f64 / 1e3,
        (interval.p99 as f64 - interval.p50 as f64) / 1e3,
        frames as f64 / arm.wall.as_secs_f64(),
    );
    println!("{:<16} {}", "", arm.applied);
}

/// Pin to `target`, then measure; a refusal is reported in the arm's note.
fn pin_and_measure(label: &'static str, target: usize, frames: u64) {
    let note = match pin_current_thread(target) {
        Ok(()) => format!("pinned to core {target}"),
        Err(error) => format!("pin refused: {error}"),
    };
    let arm = measure(label, note, frames);
    show(&arm, frames);
}

/// Raise priority, then measure; a refusal is printed in place of the row, so one
/// EPERM does not hide the rest of the table.
fn bump_and_measure(
    label: &'static str,
    priority: ThreadPriority,
    pin: Option<usize>,
    frames: u64,
) {
    match set_current_thread_priority(priority) {
        Ok(()) => {
            let note = match pin {
                Some(target) => match pin_current_thread(target) {
                    Ok(()) => format!("applied, pinned to core {target}"),
                    Err(error) => format!("applied, pin refused: {error}"),
                },
                None => "applied".to_string(),
            };
            let arm = measure(label, note, frames);
            show(&arm, frames);
        }
        Err(error) => println!("{:<16} not applied: {error}", label),
    }
}

/// `TRIT_SCHED_SPIN_US` overrides the hybrid spin window, so the p99 tail can be
/// attributed: if a wider window shrinks it, the tail is wake latency; if the tail
/// does not move, it is something taking the CPU away.
fn pacing() -> Pacing {
    match (Pacing::DEFAULT, env_u64("TRIT_SCHED_SPIN_US", 0)) {
        (Pacing::Hybrid { .. }, spin) if spin > 0 => Pacing::Hybrid {
            spin_ns: spin * 1_000,
        },
        (pacing, _) => pacing,
    }
}

fn main() {
    let frames = env_u64("TRIT_SCHED_FRAMES", 300);
    let cores = core_count();
    let single = env_arm();
    let base = current_thread_priority()
        .map(|value| value.to_string())
        .unwrap_or_else(|error| format!("unknown ({error})"));
    println!(
        "{frames} frames at 120 Hz, pacing {:?}, {cores} core(s), starting priority {base} (0 = normal){}",
        pacing(),
        match &single {
            Some(arm) => format!(", arm {arm} only"),
            None => String::new(),
        }
    );

    let wanted = |arm: &str| single.as_deref().is_none_or(|only| only == arm);

    if wanted("default") {
        let arm = measure("default", "inherited".to_string(), frames);
        show(&arm, frames);
    }

    let core = (env_u64("TRIT_SCHED_CORE", 1) as usize) % cores;
    if wanted("pin") {
        pin_and_measure("pin", core, frames);
    }
    if wanted("above") {
        bump_and_measure("above", ThreadPriority::AboveNormal, None, frames);
    }
    if wanted("high") {
        let pin = if env_flag("TRIT_SCHED_PIN", true) {
            Some(core)
        } else {
            None
        };
        let label = if pin.is_some() { "high" } else { "high(nopin)" };
        bump_and_measure(label, ThreadPriority::High, pin, frames);
    }

    println!(
        "\nthe tail is the number that matters: a frame that wakes 2 ms late is a frame the player feels"
    );
}
