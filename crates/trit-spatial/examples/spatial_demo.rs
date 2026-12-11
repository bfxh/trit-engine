//! Broad phase on its own: how many pairs a uniform grid asks the narrow phase to
//! look at, versus asking every pair, and what each step costs.
//!
//! ```text
//! cargo run --release -p trit-spatial --example spatial_demo
//! TRIT_SPATIAL_N=1000,10000,50000 cargo run --release -p trit-spatial --example spatial_demo
//! ```
//!
//! The overlap count is checked both ways: the grid path and the all-pairs path
//! must find the same number, or the demo fails instead of printing a nicer
//! number that happens to be wrong.
//!
//! Timings are best-of-7, not medians: this box is shared and the median moves
//! 20-30% between runs. Results are `black_box`ed — without that the optimizer
//! calls a pure function once, reuses the answer, and the sample measures
//! nothing (it read 0.00 ms until this was fixed).

use std::hint::black_box;
use std::time::Instant;

use trit_spatial::{Aabb, Grid};

fn env_str(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// Deterministic 64-bit LCG: the same scene every run, on every machine.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 11
    }

    /// Uniform in `0..span`.
    fn below(&mut self, span: i64) -> i64 {
        (self.next() % span as u64) as i64
    }
}

fn scene(count: usize, seed: u64) -> Vec<Aabb> {
    let mut rng = Lcg(seed);
    (0..count)
        .map(|_| {
            let center = [
                rng.below(200_000) - 100_000,
                rng.below(20_000),
                rng.below(200_000) - 100_000,
            ];
            let half = 500 + rng.below(1_000);
            Aabb::cube(center, half)
        })
        .collect()
}

/// Cell size is twice the widest box, so no box spans more than two cells on an
/// axis and a single insert touches at most eight buckets.
fn build(boxes: &[Aabb]) -> Grid {
    let widest = boxes
        .iter()
        .map(|b| b.half(0).max(b.half(1)).max(b.half(2)))
        .max()
        .unwrap_or(1);
    let mut grid = Grid::new(widest * 2);
    for &b in boxes {
        grid.insert(b);
    }
    grid
}

/// Every pair, no spatial structure: what the grid has to beat.
fn all_pairs_overlaps(boxes: &[Aabb]) -> usize {
    let mut hits = 0;
    for (index, a) in boxes.iter().enumerate() {
        for b in &boxes[index + 1..] {
            if a.overlaps(b) {
                hits += 1;
            }
        }
    }
    hits
}

fn narrow(grid: &Grid, pairs: &[(u32, u32)]) -> usize {
    pairs
        .iter()
        .filter(|&&(a, b)| {
            let (a, b) = (grid.get(a).expect("id"), grid.get(b).expect("id"));
            a.overlaps(&b)
        })
        .count()
}

/// Best of `runs`, in milliseconds.
fn best_ms<F: FnMut() -> usize>(runs: usize, mut body: F) -> (f64, usize) {
    let mut best = f64::INFINITY;
    let mut last = 0;
    for _ in 0..runs {
        let started = Instant::now();
        last = black_box(body());
        best = best.min(started.elapsed().as_secs_f64() * 1e3);
    }
    (best, last)
}

fn main() {
    let counts = env_str("TRIT_SPATIAL_N", "1000,10000");
    println!(
        "uniform grid broad phase, boxes 0.5-1.5 m half extent scattered in 200 x 20 x 200 m, best of 7"
    );

    for count in counts
        .split(',')
        .filter_map(|s| s.trim().parse::<usize>().ok())
    {
        let boxes = scene(count, 0x5eed_1234);
        let possible = count * count.saturating_sub(1) / 2;

        let (build_ms, _) = best_ms(7, || build(black_box(&boxes)).len());
        // The pair list is `black_box`ed so the optimizer cannot report a count
        // without building it: this line prices `pairs()` itself.
        let (pairs_ms, candidates) =
            best_ms(7, || black_box(build(black_box(&boxes)).pairs()).len());

        let grid = build(&boxes);
        let pairs = black_box(grid.pairs());
        let (narrow_ms, grid_hits) = best_ms(7, || narrow(&grid, &pairs));

        let (naive_ms, naive_hits) = best_ms(7, || all_pairs_overlaps(black_box(&boxes)));

        println!("{count} boxes, {} occupied cells:", grid.occupied_cells());
        println!(
            "  possible pairs {possible} -> candidates {candidates} ({:.3}%), overlaps {grid_hits}",
            candidates as f64 / possible.max(1) as f64 * 1e2
        );
        println!(
            "  grid: build {build_ms:.2} ms + pairs() {pairs_ms:.2} ms + narrow {narrow_ms:.3} ms"
        );
        println!(
            "  all pairs: {naive_ms:.2} ms ({naive_hits} overlaps); pairs() alone is {:.1}x cheaper",
            naive_ms / pairs_ms
        );
        assert_eq!(
            grid_hits, naive_hits,
            "the grid and the all-pairs pass must agree on the overlap count"
        );
    }
}
